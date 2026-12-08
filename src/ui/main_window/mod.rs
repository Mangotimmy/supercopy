//! Main window + process entry point ??port of `src/ui/MainWindow.{h,cpp}` and `src/main.cpp`.
//!
//! Progress crosses from the copy-engine workers to this UI thread exclusively through
//! `PostMessage` (coalesced snapshots, <= 20 Hz); callbacks never touch the HWND or Direct2D
//! directly (DESIGN.md sections 6/14, AGENTS.md invariant 4).

mod state_machine;
mod render_bridge;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Controls::{
    EM_SETCUEBANNER, TOOLTIP_FLAGS, TTDT_AUTOPOP, TTDT_INITIAL, TTF_ABSOLUTE, TTF_IDISHWND,
    TTF_TRACK, TTM_ADDTOOLW, TTM_SETDELAYTIME, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetCapture, GetFocus, GetKeyState, IsWindowEnabled, ReleaseCapture, SetCapture,
    SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, DragAcceptFiles, DragFinish, DragQueryFileW, RemoveWindowSubclass,
    SetWindowSubclass, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::engine::CopyEngine;
use crate::core::filter::FileFilter;
use crate::core::path_utils;
use crate::core::state_machine::{EngineState, StateMachineHarness};
use crate::core::types::{
    ConflictPolicy, CopyOptions, CopyProgress, ItemState, JobItem, JobKind, JobStatus,
    SymlinkPolicy, TransferMode,
};
use crate::platform::instance::{limit_for_run, RunLimit, RunSlot, RunSlots, SlotOutcome};
use crate::platform::settings::Settings;
use crate::platform::shell::ShellIntegration;
use crate::platform::tray::{TrayIcon, TrayMenuCommand, TRAY_MESSAGE};
use crate::platform::updater::{
    choose_update_origin, should_check_for_updates_at_startup, UpdateInfo, UpdateOrigin, Updater,
    UpdaterCancel,
};
use crate::ui::dialogs::{self, CloseWhileRunning};
use crate::ui::layout::{self, HitResult, Layout, UiHit};
use crate::ui::renderer::{
    BrowserPaneModel, FluentDevice, FluentHistoryRow, FluentQueueRow, Renderer, RowSource,
    RowView, ThemeMode, UiModel,
};
use crate::ui::settings_dialog::SettingsDialog;
use crate::ui::theme;

use state_machine::{advance_transfer_anim, EntryCounters};

// ---------------------------------------------------------------------------------------------
// Constants (port of the C++ anonymous namespace and the menu ids)
// ---------------------------------------------------------------------------------------------

const MSG_PROGRESS: u32 = WM_APP + 1;
const MSG_ITEM: u32 = WM_APP + 2;
const MSG_STATE: u32 = WM_APP + 3;
const MSG_INITIAL_LAYOUT: u32 = WM_APP + 10;
/// Dev/verification harness: open the modal settings window without mouse automation.
const MSG_OPEN_SETTINGS: u32 = WM_APP + 21;
const MSG_UPDATE_RESULT: u32 = WM_APP + 22;
const MSG_BEGIN_SHELL_TRANSFER: u32 = WM_APP + 23;
/// Off-thread job build: `wparam` = items emitted so far.
const MSG_SCAN_PROGRESS: u32 = WM_APP + 24;
/// Off-thread job build finished; the outcome is taken from the shared [`ScanWorker`].
const MSG_SCAN_FINISHED: u32 = WM_APP + 25;
/// Embedded settings child event: 1 = saved, 0 = cancelled.
const MSG_EMBEDDED_SETTINGS_EVENT: u32 = WM_APP + 27;
/// Worker-thread directory listing finished (`LPARAM` = `Box<BrowserResultPayload>`).
const MSG_BROWSER_RESULT: u32 = WM_APP + 29;
/// Worker-thread local drive + free space scan finished (`LPARAM` = `Box<DriveRefreshPayload>`).
const MSG_DRIVES_REFRESHED: u32 = WM_APP + 30;
/// Worker-thread directory file operation (mkdir / rename / delete) finished.
const MSG_BROWSER_OP_DONE: u32 = WM_APP + 31;
const MSG_LAN_EVENT: u32 = WM_APP + 32;
/// WAN share session finished its NAT/tunnel discovery on a worker thread.
const MSG_WAN_SESSION_READY: u32 = WM_APP + 34;
const MSG_SITE_TEST_RESULT: u32 = WM_APP + 33;
/// Taskbar Jump List single-instance tab activation (`wparam` = `TAB_*` constant).
const MSG_ACTIVATE_TAB: u32 = WM_APP + 38;
/// `WM_COPYDATA` tag for enqueuing a waiting transfer batch into a running instance (`--enqueue`).
const COPYDATA_ENQUEUE_BATCH: usize = 0x5343_4551;

#[derive(Clone, Debug)]
struct PendingTransferBatch {
    id: u64,
    sources: Vec<String>,
    destination: String,
    kind: JobKind,
    mode: TransferMode,
    first_is_dir: bool,
}

struct BrowserResultPayload {
    pane: usize,
    generation: u64,
    path: String,
    mount_key: Option<String>,
    result: Result<(Vec<crate::core::browser::BrowserEntry>, bool), String>,
}

struct BrowserOpPayload {
    pane: usize,
    op_name: String,
    result: Result<String, String>,
}

#[derive(Clone)]
struct BrowserPaneState {
    source: Option<crate::ui::mounts::BrowserSource>,
    path: String,
    all_entries: Vec<crate::core::browser::BrowserEntry>,
    entries: Arc<Vec<crate::core::browser::BrowserEntry>>,
    scroll: usize,
    scroll_smooth: f32,
    scroll_target: f32,
    selected: i32,
    selected_set: Arc<HashSet<usize>>,
    anchor: Option<usize>,
    sort_col: u8,
    sort_asc: bool,
    loading: bool,
    error: String,
    truncated: bool,
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
    path_editing: bool,
    filter_open: bool,
    filter_query: String,
}

impl Default for BrowserPaneState {
    fn default() -> Self {
        Self {
            source: None,
            path: String::new(),
            all_entries: Vec::new(),
            entries: Arc::new(Vec::new()),
            scroll: 0,
            scroll_smooth: 0.0,
            scroll_target: 0.0,
            selected: -1,
            selected_set: Arc::new(HashSet::new()),
            anchor: None,
            sort_col: 0,
            sort_asc: true,
            loading: false,
            error: String::new(),
            truncated: false,
            generation: 0,
            cancel: None,
            path_editing: false,
            filter_open: false,
            filter_query: String::new(),
        }
    }
}

#[derive(Clone)]
struct BrowserDragState {
    source_pane: usize,
    anchor_row: usize,
    start_dip: D2D_POINT_2F,
    current_dip: D2D_POINT_2F,
    active: bool,
    target_pane: Option<usize>,
    target_sidebar_tab: Option<u8>,
}

struct DriveRefreshPayload {
    drives: Vec<crate::platform::drives::DriveEntry>,
    free: HashMap<char, u64>,
}
/// Worker-thread SSH asks the main window to show the host-key trust prompt.
const MSG_HOST_KEY_PROMPT: u32 = crate::ui::host_key::MSG_HOST_KEY_PROMPT;
const EDIT_CONTROL_ID: i32 = 1001;

const MENU_FILE_ADD_FILES: u32 = 40001;
const MENU_FILE_ADD_FOLDER: u32 = 40002;
const MENU_FILE_REMOVE: u32 = 40003;
const MENU_FILE_CLEAR: u32 = 40004;
const MENU_FILE_EXIT: u32 = 40005;
const MENU_FILE_ADD_FTP: u32 = 40006;
const MENU_FILE_SWAP_PATHS: u32 = 40007;
const MENU_FILE_DEST_FTP: u32 = 40008;
const MENU_CTX_OPEN_EXPLORER: u32 = 40601;
const MENU_CTX_COPY_PATH: u32 = 40602;
const MENU_CTX_BROWSE_LOCAL_DEST: u32 = 40603;
const MENU_CTX_BROWSE_FTP_DEST: u32 = 40604;
const MENU_TOOLS_SETTINGS: u32 = 40101;
const MENU_TOOLS_INSTALL_SHELL: u32 = 40102;
const MENU_TOOLS_REMOVE_SHELL: u32 = 40103;
const MENU_TOOLS_ELEVATE: u32 = 40104;
const MENU_TOOLS_ALWAYS_ON_TOP: u32 = 40105;
const MENU_TOOLS_LISTING: u32 = 40106;
const MENU_TOOLS_FILTER: u32 = 40107;
const MENU_TOOLS_CLEAR_FILTER: u32 = 40108;
const MENU_THEME_SYSTEM: u32 = 40110;
const MENU_THEME_LIGHT: u32 = 40111;
const MENU_THEME_DARK: u32 = 40112;
const MENU_TOOLS_FONT: u32 = 40113;
const MENU_TOOLS_PREVIEW_DIFF: u32 = 40114;
const MENU_TOOLS_UNDO_LAST: u32 = 40115;
const MENU_TOOLS_MANIFEST_SCRUB: u32 = 40116;
const MENU_TOOLS_PREFLIGHT: u32 = 40117;
const MENU_TOOLS_EXPORT_REPORT: u32 = 40118;
const MENU_TOOLS_CONSOLE_DRAWER: u32 = 40119;
const MENU_TOOLS_CONSOLE_NATIVE: u32 = 40120;
const MENU_TOOLS_DISCOVER_SMB: u32 = 40121;
const MENU_TOOLS_PHONE_REMOTE: u32 = 40122;
const MENU_TOOLS_DEV_HUD: u32 = 40123;
const MENU_JOBMNG_MANAGE: u32 = 40301;
const MENU_JOBMNG_SCHEDULER: u32 = 40302;
const MENU_JOBMNG_FTP: u32 = 40303;
const MENU_MODE_BASE: u32 = 40400;
const MENU_LANG_BASE: u32 = 40500;
const MENU_HELP_CHECK_UPDATES: u32 = 40201;
const MENU_HELP_ABOUT: u32 = 40202;
const MENU_HELP_TOUR: u32 = 40205;
const MENU_HELP_WELCOME: u32 = 40206;
const MENU_HELP_SHORTCUTS: u32 = 40207;
const MENU_HELP_WHATS_NEW: u32 = 40208;
const MENU_HELP_LICENSE: u32 = 40203;
const MENU_BROWSER_ADD_TRANSFER: u32 = 40720;
const MENU_BROWSER_OPEN: u32 = 40735;
const MENU_BROWSER_OPEN_EXPLORER: u32 = 40736;
const MENU_HISTORY_REVEAL: u32 = 40740;
const MENU_HISTORY_COPY_SRC: u32 = 40741;
const MENU_HISTORY_CLEAR: u32 = 40743;
const WM_DEVICECHANGE_MSG: u32 = 0x0219;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

fn play_ui_sound(warning: bool) {
    // Scoped Windows sounds (AGENTS.md #3): play system notification/warning sound when enabled.
    unsafe {
        let icon = if warning {
            windows::Win32::UI::WindowsAndMessaging::MB_ICONEXCLAMATION
        } else {
            windows::Win32::UI::WindowsAndMessaging::MB_OK
        };
        let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(icon);
    }
}
const MENU_BROWSER_SET_DEST: u32 = 40721;
const MENU_BROWSER_COPY_OTHER: u32 = 40722;
const MENU_BROWSER_MOVE_OTHER: u32 = 40723;
const MENU_BROWSER_NEW_FOLDER: u32 = 40724;
const MENU_BROWSER_RENAME: u32 = 40725;
const MENU_BROWSER_DELETE: u32 = 40726;
const MENU_BROWSER_COPY_PATH: u32 = 40727;
const MENU_BROWSER_REFRESH: u32 = 40728;
const MENU_BROWSER_SELECT_ALL: u32 = 40729;

const CLASS_NAME: &str = "SuperCopyMainWindowClass";
const SNAPSHOT_RETRY_TIMER_ID: usize = 1;
const MOTION_TIMER_ID: usize = 2;
const STEPPER_REPEAT_TIMER_ID: usize = 3;
/// Animates the startup layer's spinner and dismisses it once the work and the minimum time are
/// both done.
const STARTUP_TIMER_ID: usize = 4;
const CONSOLE_POLL_TIMER_ID: usize = 5;
/// How long the startup layer stays at minimum, so a cold start does not flash.
const STARTUP_MIN_MILLIS: u64 = 700;
/// Capacity of the Tab order (the Fluent shell never has more than this many focus stops).
const FOCUS_ORDER_CAPACITY: usize = 96;
pub const TAB_TRANSFERS: u8 = 0;
pub const TAB_HISTORY: u8 = 1;
pub const TAB_SETTINGS: u8 = 2;
pub const TAB_BROWSER: u8 = 3;
pub const TAB_REMOTE_SITES: u8 = 4;
pub const TAB_LAN_TRANSFER: u8 = 5;
/// Rolling speed history length for the Fluent sparkline (about one minute at 1 Hz).
const SPEED_HISTORY_SAMPLES: usize = 60;
/// Bottom edge of the resize band the custom frame reports through `WM_NCHITTEST`.
const K_RESIZE_BORDER_DIP: f32 = 6.0;
/// Control id of the search box's native EDIT (the destination field owns `EDIT_CONTROL_ID`).
const SEARCH_CONTROL_ID: i32 = 1002;
const PATH_EDIT_CONTROL_ID: i32 = 1003;
const FILTER_EDIT_CONTROL_ID: i32 = 1004;
const SITE_NAME_EDIT_ID: i32 = 1010;
const SITE_HOST_EDIT_ID: i32 = 1011;
const SITE_PORT_EDIT_ID: i32 = 1012;
const SITE_USER_EDIT_ID: i32 = 1013;
const SITE_PASS_EDIT_ID: i32 = 1014;
const SITE_PATH_EDIT_ID: i32 = 1015;
const SITE_TIMEOUT_EDIT_ID: i32 = 1016;
const SITE_KEEPALIVE_EDIT_ID: i32 = 1017;
const LAN_MANUAL_IP_EDIT_ID: i32 = 1018;
const EM_SETPASSWORDCHAR_MSG: u32 = 0x00CC;
const EM_SETSEL_MSG: u32 = 0x00B1;
const VK_F2_VALUE: u32 = 0x71;
const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;
const WHEEL_DELTA_VALUE: i32 = 120;

/// Combines raw Win32 style bits into `WINDOW_STYLE`.
fn ws(bits: &[u32]) -> WINDOW_STYLE {
    WINDOW_STYLE(bits.iter().fold(0u32, |acc, &bit| acc | bit))
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn loword(value: usize) -> u16 {
    (value & 0xFFFF) as u16
}

fn hiword(value: usize) -> u16 {
    ((value >> 16) & 0xFFFF) as u16
}

fn signed_x(lparam: isize) -> i32 {
    (lparam as i32 & 0xFFFF) as i16 as i32
}

fn signed_y(lparam: isize) -> i32 {
    ((lparam as i32 >> 16) & 0xFFFF) as i16 as i32
}

/// One source row of the list (port of `struct SourceEntry`).
#[derive(Debug, Clone)]
struct SourceEntry {
    path: String,
    is_directory: bool,
    size: u64,
    selected: bool,
}

#[derive(Clone)]
struct QueueSnapshot {
    entries: Vec<SourceEntry>,
    destination: String,
}

#[derive(Debug, Clone, Copy)]
struct PendingItemState {
    id: u64,
    state: ItemState,
    verified: bool,
    generation: u64,
}

#[derive(Default)]
struct SnapshotState {
    pending_progress: CopyProgress,
    has_pending_progress: bool,
    pending_progress_generation: u64,
    pending_state: EngineState,
    has_pending_state: bool,
    pending_state_generation: u64,
    pending_items: Vec<PendingItemState>,
}

/// Coalesced worker -> UI snapshot (port of the C++ snapshot block). Worker threads only touch
/// this shared object and `PostMessageW`; the UI thread owns the retry timer (N2).
struct SnapshotShared {
    mutex: Mutex<SnapshotState>,
    progress_posted: AtomicBool,
    state_posted: AtomicBool,
    items_posted: AtomicBool,
    retry_needed: AtomicBool,
    run_generation: AtomicU64,
    torn_down: AtomicBool,
    post_target: AtomicUsize,
}

impl SnapshotShared {
    fn new() -> Self {
        Self {
            mutex: Mutex::new(SnapshotState::default()),
            progress_posted: AtomicBool::new(false),
            state_posted: AtomicBool::new(false),
            items_posted: AtomicBool::new(false),
            retry_needed: AtomicBool::new(false),
            run_generation: AtomicU64::new(0),
            torn_down: AtomicBool::new(false),
            post_target: AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SnapshotState> {
        self.mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn post_message(&self, message: u32) -> bool {
        let target = self.post_target.load(Ordering::Acquire) as *mut core::ffi::c_void;
        if target.is_null() {
            return false;
        }
        // SAFETY: the target HWND is only published while the window is alive (UI-1).
        let result = unsafe { PostMessageW(HWND(target), message, WPARAM(0), LPARAM(0)) };
        result.is_ok()
    }

    fn post_progress(&self, progress: CopyProgress) {
        if self.torn_down.load(Ordering::Acquire) {
            return;
        }
        let generation = self.run_generation.load(Ordering::Acquire);
        {
            let mut state = self.lock();
            state.pending_progress = progress;
            state.has_pending_progress = true;
            state.pending_progress_generation = generation;
        }
        if !self.progress_posted.swap(true, Ordering::AcqRel) && !self.post_message(MSG_PROGRESS) {
            self.progress_posted.store(false, Ordering::Release);
            self.retry_needed.store(true, Ordering::Release);
        }
    }

    fn post_item(&self, id: u64, state: ItemState, verified: bool) {
        if self.torn_down.load(Ordering::Acquire) {
            return;
        }
        let generation = self.run_generation.load(Ordering::Acquire);
        {
            let mut snapshot = self.lock();
            snapshot.pending_items.push(PendingItemState {
                id,
                state,
                verified,
                generation,
            });
        }
        if !self.items_posted.swap(true, Ordering::AcqRel) && !self.post_message(MSG_ITEM) {
            self.items_posted.store(false, Ordering::Release);
            self.retry_needed.store(true, Ordering::Release);
        }
    }

    fn post_state(&self, state: EngineState) {
        if self.torn_down.load(Ordering::Acquire) {
            return;
        }
        let generation = self.run_generation.load(Ordering::Acquire);
        {
            let mut snapshot = self.lock();
            snapshot.pending_state = state;
            snapshot.has_pending_state = true;
            snapshot.pending_state_generation = generation;
        }
        if !self.state_posted.swap(true, Ordering::AcqRel) && !self.post_message(MSG_STATE) {
            self.state_posted.store(false, Ordering::Release);
            self.retry_needed.store(true, Ordering::Release);
        }
    }
}

/// Shared updater worker state (port of `struct UpdateJob`). The worker only touches this object,
/// never the window, so a timed-out shutdown can detach safely.
struct UpdateJob {
    mutex: Mutex<UpdateJobState>,
    cancel: UpdaterCancel,
    post_target: AtomicUsize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum UpdatePhase {
    /// Checking for a newer release.
    #[default]
    Check,
    /// Downloading + SHA-256 verifying a licensed update offer.
    Download,
}

#[derive(Default)]
struct UpdateJobState {
    phase: UpdatePhase,
    done: bool,
    consumed: bool,
    ok: bool,
    info: UpdateInfo,
    error: String,
    /// Verified download staged for the self-replace step (Download phase).
    staged_path: String,
}

/// Parsed command line (port of `CommandLineOptions` in `src/main.cpp`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandLineOptions {
    /// `--selftest`: run the headless render/copy self-test instead of the normal loop.
    pub self_test: bool,
    /// `--fail-render`: hidden developer flag used with `--selftest` to prove the harness fails.
    pub inject_render_failure: bool,
    /// `--settings-dialog`: hidden verification flag that opens the settings dialog at startup.
    pub open_settings: bool,
    /// `--tab <transfers|lan|sites|history|settings>`: taskbar Jump List target tab.
    pub initial_tab: Option<u8>,
    /// `--settings-page <index>`: optional Settings sub-page index (e.g., `5` for Integration).
    pub initial_settings_page: Option<usize>,
    /// `--enqueue`: append this transfer batch to a running instance's waiting queue if busy.
    pub enqueue_if_busy: bool,
    /// `--move`: the `--sources` preload is a Move instead of a Copy.
    pub move_requested: bool,
    /// `--install-shell`: hidden maintenance entry point.
    pub install_shell: bool,
    /// `--uninstall-shell`: hidden maintenance entry point.
    pub uninstall_shell: bool,
    /// `--copy-src <path>`: self-test copy source.
    pub copy_source: String,
    /// `--copy-dst <path>`: self-test copy destination.
    pub copy_destination: String,
    /// `--sources <path>...`: Explorer/CLI preload (every path until the next `--option`).
    pub sources: Vec<String>,
    /// `--install`: install application into LocalAppData and configure shell integration.
    pub install_app: bool,
    /// `--uninstall`: cleanly remove application and shell integration.
    pub uninstall_app: bool,
    /// `/job=<name>`: execute a named job from `jobs.json`.
    pub job_name: String,
    /// `--auto-close`: close window when transfer completes without errors.
    pub auto_close: bool,
    /// `--tray`: run in tasktray minimized.
    pub run_in_tray: bool,
    /// `--delete`: shell delete verb requested.
    pub delete_requested: bool,
    /// `--no-confirm-del`: skip delete confirmation.
    pub no_confirm_del: bool,
    /// `--move-no-overwrite`: move with no overwrite requested.
    pub move_no_overwrite: bool,
    /// `--paste`: fill the source list from the clipboard `CF_HDROP` file list (SuperPaste verb).
    pub paste_requested: bool,
    /// `--dest <dir>`: destination folder supplied by the shell (SuperPaste) instead of the picker.
    pub destination: String,
    /// `--copy-mode <label>`: transfer mode registered by the Settings "Shell right click Copy mode".
    pub copy_mode: String,
    /// `--no-confirm`: the shell asked for Copy/Move/Paste to run without confirmation prompts.
    pub no_confirm: bool,
    /// `--confirm`: the shell asked for a confirmation on every drag/drop transfer.
    pub confirm_every_time: bool,
    /// `--journal <path>`: crash-safe resume journal file path (Feature #1).
    pub journal_path: String,
    /// `--undo-log <path>`: write undo transaction log during transfer (Feature #5).
    pub undo_log_path: String,
    /// `--undo <path>`: headless rollback of a recorded undo transaction log (Feature #5).
    pub undo_rollback_path: String,
    /// `--diff-preview`: headless preview diff tree without mutating disk (Feature #4).
    pub diff_preview: bool,
    /// `--json-progress`: headless NDJSON progress stream & structured exit code (Feature #13).
    pub json_progress: bool,
    /// `--manifest-create <path>`: generate a SHA-256 hash manifest (Feature #16).
    pub manifest_create_path: String,
    /// `--manifest-scrub <path>`: verify files against a SHA-256 hash manifest (Feature #16).
    pub manifest_scrub_path: String,
    /// `--auto-pause-network`: pause transfer automatically on network drop (Feature #17).
    pub auto_pause_network: bool,
    /// `--preflight`: run pre-flight health check on sources & destination (Feature #19).
    pub preflight_check: bool,
    /// `--dedupe`: scan & hardlink-deduplicate duplicate files in sources (Feature #3).
    pub dedupe_apply: bool,
    /// `--portable`: store settings/jobs/logs beside SuperCopy.exe (Feature #20).
    pub portable_mode: bool,
    /// `--report-html <path>`: export HTML run report after headless transfer (Feature #14).
    pub report_html_path: String,
    /// `--report-csv <path>`: export CSV run report after headless transfer (Feature #14).
    pub report_csv_path: String,
    /// `--pack-sfx <output.exe>`: package `--sources` into a Self-Hosting SFX executable (T2-1).
    pub pack_sfx_path: String,
    /// `--pack-iso <output.iso>`: package `--sources` into an ISO 9660 + Joliet `.iso` image (T2-3).
    pub pack_iso_path: String,
    /// `--iso-label <label>`: optional volume label for `--pack-iso`.
    pub iso_label: String,
    /// `--skip-build-caches`: exclude `node_modules`/`target`/`.vs`/`.git` when packing SFX/ISO.
    pub skip_build_caches: bool,
    /// `--no-sfx`: bypass automatic Self-Hosting SFX extraction if running an SFX binary.
    pub no_sfx: bool,
    /// `--silent`: run SFX self-extraction headlessly without UI or Explorer popup.
    pub silent: bool,
}

impl CommandLineOptions {
    /// Parses the process command line (`std::env::args_os`, executable skipped).
    pub fn parse_command_line() -> Self {
        Self::parse_args(std::env::args_os().skip(1))
    }

    /// Parses an argument iterator that does not contain the executable name.
    pub fn parse_args<I, S>(arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let arguments: Vec<String> = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_string_lossy().into_owned())
            .collect();

        let mut options = Self::default();
        let mut index = 0usize;
        while index < arguments.len() {
            let argument = arguments[index].as_str();
            match argument {
                "--selftest" | "--self-test" => options.self_test = true,
                "--fail-render" => options.inject_render_failure = true,
                "--settings-dialog" => options.open_settings = true,
                "--settings" => options.initial_tab = Some(TAB_SETTINGS),
                "--settings-page" => {
                    if index + 1 < arguments.len() {
                        index += 1;
                        if let Ok(page) = arguments[index].parse::<usize>() {
                            options.initial_settings_page = Some(page);
                            options.initial_tab = Some(TAB_SETTINGS);
                        }
                    }
                }
                "--enqueue" => options.enqueue_if_busy = true,
                "--tab" => {
                    if index + 1 < arguments.len() {
                        index += 1;
                        options.initial_tab = match arguments[index].to_ascii_lowercase().as_str() {
                            "transfers" | "transfer" => Some(TAB_TRANSFERS),
                            "history" => Some(TAB_HISTORY),
                            "settings" => Some(TAB_SETTINGS),
                            "sites" | "remote" => Some(TAB_REMOTE_SITES),
                            "lan" | "p2p" => Some(TAB_LAN_TRANSFER),
                            _ => None,
                        };
                    }
                }
                "--copy-src" => {
                    if index + 1 < arguments.len() {
                        index += 1;
                        options.copy_source = arguments[index].clone();
                    }
                }
                "--copy-dst" => {
                    if index + 1 < arguments.len() {
                        index += 1;
                        options.copy_destination = arguments[index].clone();
                    }
                }
                "--dest" => {
                    // A following option means the value is missing: stay safely ignored.
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.destination = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--dest=") => {
                    options.destination = arg[7..].trim_matches('"').to_string();
                }
                "--paste" => options.paste_requested = true,
                "--copy-mode" => {
                    // A following option means the value is missing: stay safely ignored.
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.copy_mode = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--copy-mode=") => {
                    options.copy_mode = arg[12..].trim_matches('"').to_string();
                }
                "--no-confirm" => options.no_confirm = true,
                "--confirm" => options.confirm_every_time = true,
                "--sources" => {
                    // Consume every following path until the next option (Explorer passes paths).
                    while index + 1 < arguments.len() {
                        let next = &arguments[index + 1];
                        if next.starts_with("--") {
                            break;
                        }
                        options.sources.push(next.clone());
                        index += 1;
                    }
                }
                "--move" => options.move_requested = true,
                "--move-no-overwrite" => {
                    options.move_requested = true;
                    options.move_no_overwrite = true;
                }
                "--delete" => options.delete_requested = true,
                "--no-confirm-del" => options.no_confirm_del = true,
                "--auto-close" => options.auto_close = true,
                "--tray" => options.run_in_tray = true,
                "--install-shell" => options.install_shell = true,
                "--uninstall-shell" => options.uninstall_shell = true,
                "--install" => options.install_app = true,
                "--uninstall" => options.uninstall_app = true,
                "--diff-preview" => options.diff_preview = true,
                "--json-progress" => options.json_progress = true,
                "--auto-pause-network" => options.auto_pause_network = true,
                "--preflight" => options.preflight_check = true,
                "--dedupe" => options.dedupe_apply = true,
                "--portable" => options.portable_mode = true,
                "--journal" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.journal_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--journal=") => {
                    options.journal_path = arg[10..].trim_matches('"').to_string();
                }
                "--undo-log" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.undo_log_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--undo-log=") => {
                    options.undo_log_path = arg[11..].trim_matches('"').to_string();
                }
                "--undo" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.undo_rollback_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--undo=") => {
                    options.undo_rollback_path = arg[7..].trim_matches('"').to_string();
                }
                "--manifest-create" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.manifest_create_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--manifest-create=") => {
                    options.manifest_create_path = arg[18..].trim_matches('"').to_string();
                }
                "--manifest-scrub" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.manifest_scrub_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--manifest-scrub=") => {
                    options.manifest_scrub_path = arg[17..].trim_matches('"').to_string();
                }
                "--report-html" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.report_html_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--report-html=") => {
                    options.report_html_path = arg[14..].trim_matches('"').to_string();
                }
                "--report-csv" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.report_csv_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--report-csv=") => {
                    options.report_csv_path = arg[13..].trim_matches('"').to_string();
                }
                arg if arg.starts_with("/job=") || arg.starts_with("--job=") => {
                    let cut = if arg.starts_with("/job=") { 5 } else { 6 };
                    options.job_name = arg[cut..].trim_matches('"').to_string();
                }
                arg if arg == "--job" => {
                    if index + 1 < arguments.len() {
                        index += 1;
                        options.job_name = arguments[index].trim_matches('"').to_string();
                    }
                }
                "--pack-sfx" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.pack_sfx_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--pack-sfx=") => {
                    options.pack_sfx_path = arg[11..].trim_matches('"').to_string();
                }
                "--pack-iso" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.pack_iso_path = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--pack-iso=") => {
                    options.pack_iso_path = arg[11..].trim_matches('"').to_string();
                }
                "--iso-label" => {
                    if index + 1 < arguments.len() && !arguments[index + 1].starts_with("--") {
                        index += 1;
                        options.iso_label = arguments[index].trim_matches('"').to_string();
                    }
                }
                arg if arg.starts_with("--iso-label=") => {
                    options.iso_label = arg[12..].trim_matches('"').to_string();
                }
                "--skip-build-caches" => options.skip_build_caches = true,
                "--no-sfx" => options.no_sfx = true,
                "--silent" => options.silent = true,
                _ => {}
            }
            index += 1;
        }
        options
    }
}

/// Main application window (port of `class MainWindow`).
struct SiteTestResultPayload {
    generation: u64,
    message: String,
}

struct RemoteSiteWorkspaceState {
    selected_idx: i32,
    active_tab: u8,
    draft: crate::core::remote::credentials::FtpSite,
    show_password: bool,
    anonymous: bool,
    unc_custom_auth: bool,
    port_manually_edited: bool,
    suppress_port_track: bool,
    status_text: String,
    testing: bool,
    test_gen: u64,
    name_edit: HWND,
    host_edit: HWND,
    port_edit: HWND,
    user_edit: HWND,
    pass_edit: HWND,
    path_edit: HWND,
    timeout_edit: HWND,
    keepalive_edit: HWND,
    smb_scanning: bool,
    smb_hosts: Vec<crate::platform::smb_discovery::SmbHost>,
    smb_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RemoteSiteWorkspaceState {
    fn new() -> Self {
        Self {
            selected_idx: -1,
            active_tab: 0,
            draft: crate::core::remote::credentials::FtpSite::default(),
            show_password: false,
            anonymous: false,
            unc_custom_auth: false,
            port_manually_edited: false,
            suppress_port_track: false,
            status_text: String::new(),
            testing: false,
            test_gen: 0,
            name_edit: HWND(std::ptr::null_mut()),
            host_edit: HWND(std::ptr::null_mut()),
            port_edit: HWND(std::ptr::null_mut()),
            user_edit: HWND(std::ptr::null_mut()),
            pass_edit: HWND(std::ptr::null_mut()),
            path_edit: HWND(std::ptr::null_mut()),
            timeout_edit: HWND(std::ptr::null_mut()),
            keepalive_edit: HWND(std::ptr::null_mut()),
            smb_scanning: false,
            smb_hosts: Vec::new(),
            smb_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn all_edits(&self) -> [HWND; 8] {
        [
            self.name_edit,
            self.host_edit,
            self.port_edit,
            self.user_edit,
            self.pass_edit,
            self.path_edit,
            self.timeout_edit,
            self.keepalive_edit,
        ]
    }
}

struct LanIncomingOfferInfo {
    session_token: String,
    sender_hostname: String,
    sender_ip: String,
    file_count: usize,
    total_bytes: u64,
    pin: String,
    files: Vec<crate::net_transfer::protocol::ManifestFileEntry>,
    receive_dir: std::path::PathBuf,
    #[allow(dead_code)]
    expires_in_secs: u32,
    payload_is_dir: bool,
}

/// Delivered by the WAN discovery worker thread (`MSG_WAN_SESSION_READY`).
struct WanSessionStartResult {
    result: Result<crate::net_transfer::share_code::WanShareSenderHandle, String>,
    share_code_port: u16,
}

struct LanWorkspaceState {
    service: Option<crate::net_transfer::engine::LanTransferService>,
    manual_ip_edit: HWND,
    local_ips: Vec<std::net::Ipv4Addr>,
    active_port: u16,
    firewall: crate::net_transfer::firewall::FirewallStatus,
    peers: Vec<crate::net_transfer::discovery::DiscoveredPeer>,
    selected_peer: i32,
    /// Peer row indices checked for a concurrent multi-device send.
    checked_peers: std::collections::HashSet<std::net::SocketAddrV4>,
    queued_paths: Vec<std::path::PathBuf>,
    queued_excluded: HashSet<std::path::PathBuf>,
    receive_dir: std::path::PathBuf,
    incoming_offer: Option<LanIncomingOfferInfo>,
    transfer_active: bool,
    transfer_title: String,
    transfer_progress01: f32,
    transfer_speed_text: String,
    transfer_eta_text: String,
    transfer_status_text: String,
    sha256_verified: bool,
    has_resume_scpart: bool,
    /// Active right-card tab (`Send` vs `Receive`).
    active_right_tab: crate::ui::renderer::LanRightTab,
    /// True while files are dragged over the LAN dropzone.
    drag_over: bool,
    /// A persistent share-code receive session is running (the enter button becomes "stop").
    share_recv_active: bool,
    /// P2P page state machine; Completed must never fall back to WaitingForCode.
    phase: crate::ui::renderer::P2pPhase,
    /// Per-file progress rows for the current/last transfer.
    file_rows: Vec<crate::ui::renderer::LanFileRow>,
    /// Summary for the Completed card.
    completed_summary: Option<crate::ui::renderer::LanSummaryView>,
    /// Transfer id of the LAN transfer currently reflected in the UI (0 = none).
    active_transfer_id: u64,
    /// Outstanding sender transfer ids for a concurrent multi-device send.
    multi_pending: std::collections::HashSet<u64>,
    /// Per-destination rows for a concurrent send.
    target_rows: Vec<crate::ui::renderer::LanTargetProgress>,
    target_by_transfer: std::collections::HashMap<u64, usize>,
    /// Per-target `(last_file_id, last_file_bytes)` for monotonic byte accounting.
    target_file_state: std::collections::HashMap<usize, (u32, u64)>,
    /// Live P2P panel shown after the peer connects/accepts.
    p2p_live: bool,
    p2p_local_name: String,
    p2p_peer_name: String,
    p2p_payload_is_dir: bool,
    p2p_current_item: String,
    p2p_incoming: bool,
    /// Received file/folder paths collected during the active P2P receive batch.
    received_items: Vec<std::path::PathBuf>,
    /// Sender-driven active session transport mode (temporary override; never overwrites saved default).
    session_transport_mode: Option<String>,
    /// Active WAN relay mode / Cloudflare fallback warning banner text.
    relay_warning_text: String,
    /// Deferred payload for the P2P received-files dialog
    /// (`recv_dir`, unique item paths, SHA-256 verified). Presented by `message_loop` after
    /// `DispatchMessageW` returns — never from inside a window procedure.
    pending_received_dialog: Option<(std::path::PathBuf, Vec<std::path::PathBuf>, bool)>,
    /// Re-entrancy guard preventing stacked P2P received-files modals.
    received_dialog_open: bool,
}

impl LanWorkspaceState {
    fn new() -> Self {
        Self {
            service: None,
            manual_ip_edit: HWND(std::ptr::null_mut()),
            local_ips: Vec::new(),
            active_port: crate::net_transfer::discovery::DEFAULT_LAN_PORT,
            firewall: crate::net_transfer::firewall::FirewallStatus {
                allowed: true,
                detail: String::new(),
            },
            peers: Vec::new(),
            selected_peer: -1,
            checked_peers: std::collections::HashSet::new(),
            queued_paths: Vec::new(),
            queued_excluded: HashSet::new(),
            receive_dir: crate::net_transfer::engine::default_lan_receive_dir(),
            incoming_offer: None,
            transfer_active: false,
            transfer_title: String::new(),
            transfer_progress01: 0.0,
            transfer_speed_text: String::new(),
            transfer_eta_text: String::new(),
            transfer_status_text: String::new(),
            sha256_verified: false,
            has_resume_scpart: false,
            active_right_tab: crate::ui::renderer::LanRightTab::Send,
            drag_over: false,
            share_recv_active: false,
            phase: crate::ui::renderer::P2pPhase::Idle,
            file_rows: Vec::new(),
            completed_summary: None,
            active_transfer_id: 0,
            multi_pending: std::collections::HashSet::new(),
            target_rows: Vec::new(),
            target_by_transfer: std::collections::HashMap::new(),
            target_file_state: std::collections::HashMap::new(),
            p2p_live: false,
            p2p_local_name: String::new(),
            p2p_peer_name: String::new(),
            p2p_payload_is_dir: false,
            p2p_current_item: String::new(),
            p2p_incoming: false,
            received_items: Vec::new(),
            session_transport_mode: None,
            relay_warning_text: String::new(),
            pending_received_dialog: None,
            received_dialog_open: false,
        }
    }

    fn reset_stopped(&mut self, status_text: String) {
        self.transfer_active = false;
        self.p2p_live = false;
        self.transfer_progress01 = 0.0;
        self.transfer_title.clear();
        self.transfer_speed_text.clear();
        self.transfer_eta_text.clear();
        self.sha256_verified = false;
        self.p2p_current_item.clear();
        self.p2p_peer_name.clear();
        self.session_transport_mode = None;
        self.relay_warning_text.clear();
        self.phase = crate::ui::renderer::P2pPhase::Idle;
        self.transfer_status_text = status_text;
        self.received_items.clear();
        // A cancelled/stopped session must never pop a stale received-files summary later.
        self.pending_received_dialog = None;
    }
}

/// Merges newly received paths into a pending "Files Received" summary without duplicates.
///
/// LAN completion and WAN batch completion both feed one window; if a second batch finishes
/// before the first summary is shown, its paths join the pending list instead of replacing it.
fn merge_pending_received(
    pending: &mut Option<(std::path::PathBuf, Vec<std::path::PathBuf>, bool)>,
    recv_dir: std::path::PathBuf,
    items: Vec<std::path::PathBuf>,
    verified: bool,
) {
    match pending.as_mut() {
        Some((_pending_dir, pending_items, pending_verified)) => {
            merge_received_items(pending_items, items);
            // A summary is "verified" only if every merged completion was verified.
            *pending_verified = *pending_verified && verified;
        }
        None => {
            *pending = Some((recv_dir, items, verified));
        }
    }
}

fn merge_received_items(
    existing: &mut Vec<std::path::PathBuf>,
    incoming: Vec<std::path::PathBuf>,
) {
    fn key(path: &std::path::Path) -> String {
        path.to_string_lossy().to_ascii_lowercase()
    }
    let mut seen: std::collections::HashSet<String> =
        existing.iter().map(|p| key(p)).collect();
    for path in incoming {
        if seen.insert(key(&path)) {
            existing.push(path);
        }
    }
}

/// Fills the `{}` placeholders of a translated template from left to right.
fn fill_template(template: &str, args: &[String]) -> String {
    let mut out = template.to_string();
    for arg in args {
        out = out.replacen("{}", arg, 1);
    }
    out
}

/// Maps one core share-code event to translated status text for the LAN panel / share modal.
fn share_event_text(event: &crate::net_transfer::share_code::ShareCodeEvent) -> String {
    use crate::net_transfer::share_code::{ShareCodeEvent as Ev, ShareFailureKind};
    use crate::ui::i18n::t;
    match event {
        Ev::Connecting { attempt, .. } => {
            fill_template(t("share.status.connecting"), &[attempt.to_string()])
        }
        Ev::ConnectedWaitingForFiles { peer_name, .. } => {
            if !peer_name.is_empty() {
                format!("{peer_name} · {}", t("share.status.connected_waiting"))
            } else {
                t("share.status.connected_waiting").to_string()
            }
        }
        Ev::WaitingForFiles => t("share.status.connected_waiting").to_string(),
        Ev::ReceivingFile {
            name,
            index,
            total,
        } => fill_template(
            t("share.status.receiving"),
            &[name.clone(), index.to_string(), total.to_string()],
        ),
        Ev::TransferProgress {
            current_file,
            bytes_transferred,
            total_bytes,
            ..
        } => format!(
            "{} · {} / {}",
            current_file,
            format_bytes_for_ui(*bytes_transferred),
            format_bytes_for_ui(*total_bytes)
        ),
        Ev::FileDone { name, .. } => fill_template(t("share.status.file_done"), &[name.clone()]),
        Ev::BatchDone { bytes } => fill_template(
            t("share.status.batch_done"),
            &[format_bytes_for_ui(*bytes)],
        ),
        Ev::SenderBatchDone { bytes } => fill_template(
            t("share.status.sender_batch_done"),
            &[format_bytes_for_ui(*bytes)],
        ),
        Ev::SenderBatchFailed { detail } => {
            fill_template(t("share.status.sender_batch_failed"), &[detail.clone()])
        }
        Ev::Retry { kind, endpoints, .. } => match kind {
            ShareFailureKind::Refused | ShareFailureKind::Rejected => {
                fill_template(t("share.status.retry_refused"), &[endpoints.clone()])
            }
            _ => fill_template(t("share.status.retry_timeout"), &[endpoints.clone()]),
        },
        Ev::Failed { kind, detail } => {
            let lower = detail.to_ascii_lowercase();
            if *kind == ShareFailureKind::InvalidCode {
                fill_template(t("share.status.invalid_code"), &[detail.clone()])
            } else if lower.contains("closed the session")
                || lower.contains("closed the connection")
                || lower.contains("source pc disconnected")
            {
                crate::ui::i18n::tf("share.status.sender_disconnected").to_string()
            } else {
                fill_template(t("share.status.failed_terminal"), &[detail.clone()])
            }
        }
        Ev::SenderWaitingForPeer => t("share.status.sender_waiting").to_string(),
        Ev::SenderPeerConnected { peer_name, .. } => {
            if !peer_name.is_empty() {
                format!("{peer_name} · {}", t("share.status.sender_peer_connected"))
            } else {
                t("share.status.sender_peer_connected").to_string()
            }
        }
        Ev::RelayStatus {
            active_mode,
            fallback_reason,
            ..
        } => {
            if fallback_reason.is_some() {
                fill_template(
                    crate::ui::i18n::tf("share.relay.cloudflare_missing_fallback"),
                    &[active_mode.clone()],
                )
            } else {
                fill_template(
                    crate::ui::i18n::tf("share.relay.active_mode"),
                    &[active_mode.clone()],
                )
            }
        }
        Ev::SenderWaitingForFiles => t("share.status.sender_waiting_files").to_string(),
        Ev::SenderMapping {
            mapped,
            verified,
            method,
            port,
            external_port,
            wan_ip,
            lan_ip,
            in_firewall_range: _,
        } => {
            let lan = lan_ip
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "?".to_string());
            let external = external_port.unwrap_or(*port);
            let wan = wan_ip
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "?".to_string());
            match method {
                Some(crate::net_transfer::discovery::MappingMethod::Tunnel) => fill_template(
                    t("share.status.sender_tunnel_active"),
                    &[wan, external.to_string()],
                ),
                Some(crate::net_transfer::discovery::MappingMethod::Stun) => fill_template(
                    t("share.status.sender_stun_candidate"),
                    &[wan, external.to_string()],
                ),
                _ if *mapped && *verified => {
                    let method = method
                        .map(|method| method.label().to_string())
                        .unwrap_or_else(|| "UPnP".to_string());
                    fill_template(
                        t("share.status.sender_mapping_ok"),
                        &[method, external.to_string(), lan, port.to_string()],
                    )
                }
                _ if *mapped => fill_template(
                    t("share.status.sender_mapping_unverified"),
                    &[external.to_string(), lan, port.to_string()],
                ),
                _ => fill_template(
                    t("share.status.sender_mapping_failed"),
                    &[external.to_string(), lan, port.to_string()],
                ),
            }
        }
        Ev::SenderCgnat => t("share.status.sender_cgnat").to_string(),
        Ev::AutoCloseCountdown { remaining_secs } => {
            let m = remaining_secs / 60;
            let s = remaining_secs % 60;
            format!("{} ({m:02}:{s:02})", t("share.status.sender_waiting"))
        }
        Ev::ClipboardReceived { payload } => {
            if payload.is_image() {
                let kb = (payload.byte_len() + 1023) / 1024;
                fill_template(t("share.clipboard_received_image"), &[kb.to_string()])
            } else {
                fill_template(
                    t("share.clipboard_received_text"),
                    &[payload.text_preview(48)],
                )
            }
        }
        Ev::ClipboardSent { is_image, bytes } => {
            let desc = if *is_image {
                format!("PNG {} KB", (bytes + 1023) / 1024)
            } else {
                format!("{bytes} B")
            };
            fill_template(t("share.clipboard_sent"), &[desc])
        }
        Ev::SenderTunnelReady { endpoint, .. } => fill_template(
            t("share.status.sender_tunnel_active"),
            &[endpoint.ip().to_string(), endpoint.port().to_string()],
        ),
        Ev::SenderPeerDisconnected => {
            crate::ui::i18n::tf("share.status.peer_disconnected").to_string()
        }
        Ev::Stopped => t("share.status.stopped").to_string(),
    }
}

pub struct MainWindow {
    instance: HINSTANCE,
    hwnd: HWND,
    edit: HWND,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    edit_subclassed: bool,
    dpi: u32,
    menu_bar: HMENU,
    /// Throw-away popup that wraps `menu_bar`'s five submenus for the `⋯` flyout.
    ///
    /// Popping `menu_bar` itself made Windows measure a *bar* as a popup: a 3-DIP-wide shell.
    app_menu: HMENU,

    renderer: Renderer,
    layout: Layout,

    hovered: UiHit,
    pressed: UiHit,
    focused: UiHit,
    focus_visible: bool,
    hovered_row: i32,
    focused_row: i32,
    mode_index: i32,
    mouse_tracking: bool,
    rail_scroll_offset: f32,
    rail_scroll_target: f32,
    list_scroll_smooth: f32,
    list_scroll_target: f32,

    tooltip: HWND,
    tooltip_tool_added: bool,
    tooltip_visible: bool,
    last_mouse_pixel: POINT,
    tooltip_text: String,
    tooltip_measure: String,
    tooltip_available: f32,
    tooltip_caption: bool,
    tooltip_truncated: bool,
    tooltip_measured: bool,

    high_contrast: bool,
    reduced_motion: bool,
    pub theme_mode: ThemeMode,
    pub transfer_mode: crate::core::types::TransferMode,
    cancel_pending: bool,
    display_progress: f32,
    motion_active: bool,
    motion_end_tick: u64,
    run_start_tick: u64,
    last_elapsed_seconds: u64,
    /// Which speed readout the status strip shows (`speedDisplayMode` + the three toggles).
    speed_display: crate::platform::speed::SpeedDisplay,
    /// Rolling source/destination/total rate sampler for the status strip.
    speed_sampler: crate::platform::speed::SpeedSampler,
    /// Tick of the last applied progress update (`infoUpdateSpanMs` refresh cadence).
    last_info_update_tick: u64,

    entries: Vec<SourceEntry>,
    entry_keys: HashSet<String>,
    entry_item_ids: Vec<Vec<u64>>,
    entry_states: Vec<ItemState>,
    item_states: HashMap<u64, ItemState>,
    item_verified: HashMap<u64, bool>,
    item_id_to_source: HashMap<u64, String>,
    last_failed_sources: Vec<String>,
    last_failure_reason: String,
    active_error_expanded: bool,
    item_id_to_entry: HashMap<u64, usize>,
    entry_counters: Vec<EntryCounters>,
    pub filter_query: String,
    pub filtered_indices: Vec<usize>,
    undo_stack: Vec<QueueSnapshot>,
    redo_stack: Vec<QueueSnapshot>,

    options: CopyOptions,
    destination: String,
    policy_index: i32,
    worker_setting: i32,
    destination_invalid: bool,
    destination_error: String,
    scroll_offset: i32,
    selection_anchor: i32,

    running: bool,
    paused: bool,
    current_kind: JobKind,
    engine_state: EngineState,
    progress: CopyProgress,
    has_progress: bool,
    result_text: String,

    settings: Settings,
    tray: TrayIcon,
    app_icon: HICON,
    taskbar_created_message: u32,
    tray_available: bool,
    tray_hidden: bool,
    exit_requested: bool,
    settings_open: bool,
    last_tray_update_tick: u64,

    cli_move_requested: bool,
    cli_no_confirm_del: bool,
    cli_no_confirm_ops: bool,
    cli_confirm_every_time: bool,
    cli_auto_close: bool,
    cli_run_in_tray: bool,
    /// Off-thread job builder (directory scan + remote listing) while a run is being prepared.
    scan_worker: Option<ScanWorker>,
    /// True from `start_operation` until the scanned item list has been applied or dropped.
    scanning: bool,
    /// Destination/mode snapshot taken when the scan started (the window stays live meanwhile).
    pending_scan: Option<PendingScan>,
    /// Cross-process run slot held for the current run (`maxProcs` / `noWaitProcs`).
    run_slot: Option<RunSlot>,
    /// Cancellation flag while the run waits for a free cross-process slot.
    slot_wait_cancel: Option<Arc<AtomicBool>>,
    /// True while the run is waiting for another instance to finish (`maxProcs` reached).
    waiting_for_slot: bool,
    shell_auto_start_pending: bool,
    pending_shell_kind: JobKind,
    startup_update_check_done: bool,
    /// `/job=<name>` unattended mode: headless, no prompts/dialogs, exit code from the run result.
    unattended: bool,
    /// The job being run unattended (for the per-job log and messages).
    unattended_job: Option<crate::platform::jobs::JobDefinition>,
    /// Set once the unattended run has posted its exit code (prevents a second quit).
    unattended_finished: bool,

    update_thread: Option<JoinHandle<()>>,
    update_running: Arc<AtomicBool>,
    update_job: Option<Arc<UpdateJob>>,
    update_manual: bool,

    snapshot: Arc<SnapshotShared>,
    shutdown_timed_out: bool,
    ui_exception: bool,
    last_draw_result: windows::core::HRESULT,
    paint_count: i32,
    closing: bool,
    self_test_mode: bool,
    simulation_mode: bool,

    fluent_sidebar_tab: u8,
    settings_return_tab: u8,
    /// The sidebar is collapsed to the window edge (the hamburger's toggle state).
    sidebar_collapsed: bool,
    sidebar_anim_t: f32,
    console_anim_t: f32,
    settings_anim_t: f32,
    settings_anim_opening: bool,
    settings_anim_active: bool,
    transfer_anim_phase: f32,
    clear_anim_active: bool,
    clear_anim_t: f32,
    removing_rows: Vec<crate::ui::renderer::RemovingRowAnim>,
    history_clear_anim_active: bool,
    history_clear_anim_t: f32,
    history_clear_mode: u8, // 0 = all, 1 = completed, 2 = failed/canceled
    history_removing_rows: Vec<crate::ui::renderer::RemovingRowAnim>,
    nav_pill_y: f32,
    page_anim_t: f32,
    cursor_x: f32,
    cursor_y: f32,
    cursor_inside: bool,
    onboarding_open: bool,
    onboarding_step: usize,
    onboarding_spotlight: D2D_RECT_F,
    onboarding_pulse_phase: f32,
    sidebar_devices_scroll: usize,
    modal_kind: crate::ui::renderer::FluentModalKind,
    modal_hidden_children: Vec<HWND>,
    modal_anim_t: f32,
    modal_share_code: String,
    modal_share_meta: String,
    modal_share_status: String,
    modal_share_copied: bool,
    modal_share_qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    modal_share_skip_cache: bool,
    modal_share_clipboard_sync: bool,
    clipboard_listener_active: bool,
    clipboard_echo_guard: crate::net_transfer::clipboard_portal::ClipboardEchoGuard,
    modal_input_text: String,
    /// Inline validation error shown inside the "enter share code" dialog.
    modal_input_error: String,
    /// Last clipboard share code offered on focus so we never re-prompt for the same code.
    last_sniffed_share_code: String,
    modal_speed_mb: u32,
    modal_focused_btn: usize,
    settings_async_status: std::sync::Arc<
        std::sync::Mutex<Option<(Option<String>, Option<bool>, Option<String>)>>,
    >,
    modal_about_specs: Vec<(String, String)>,
    modal_about_copied: bool,
    modal_confirm_prompt: String,
    pending_confirm_kind: Option<JobKind>,
    confirmed_in_app: bool,
    active_graph_expanded: bool,
    pending_batches: std::collections::VecDeque<PendingTransferBatch>,
    next_batch_id: u64,
    wan_share_sender: Option<crate::net_transfer::share_code::WanShareSenderHandle>,
    /// A background thread is running the WAN NAT/tunnel discovery; ignore duplicate clicks.
    wan_session_pending: bool,
    wan_share_recv_cancel: Option<Arc<AtomicBool>>,
    wan_share_recv_clip_tx: Option<std::sync::mpsc::Sender<crate::net_transfer::clipboard_portal::ClipboardPayload>>,
    web_remote: Option<crate::net_transfer::web_remote::WebRemoteServer>,
    /// Latched render mode active for this process lifetime (switching in Settings prompts Restart).
    active_render_mode: Option<crate::platform::gpu_compute::ComputeMode>,
    /// Optional user-dragged top-left DIP position of the Developer Mode HUD.
    hud_pos: Option<(f32, f32)>,
    hud_dragging: bool,
    hud_drag_offset: (f32, f32),
    last_motion_instant: Instant,
    last_reveal_invalidate: Instant,
    completion_flash_t: f32,
    high_res_timer_active: bool,
    queue_scroll: usize,
    /// The composer page (source list, destination, options) is open.
    composer_open: bool,
    /// Dedicated connected-peer Drop File Area sub-page under LAN Transfer.
    lan_peer_drop_page_open: bool,
    /// Cached Windows system dark-mode flag (refreshed on `WM_SETTINGCHANGE`/`WM_DISPLAYCHANGE`).
    cached_system_dark: bool,
    /// Prevents overlapping background drive enumerations during `WM_DEVICECHANGE` bursts.
    drive_refresh_in_flight: Arc<AtomicBool>,
    /// Pure Direct2D SwapChain1 Settings view state (replaces 40+ Win32 child HWNDs).
    d2d_settings: crate::ui::settings_view::SettingsViewState,
    /// Single on-demand floating native EDIT shown only while actively typing in a D2D Settings text field.
    settings_inline_edit: HWND,
    /// Isolated composer draft used when `self.running && self.composer_open` so queueing a new
    /// batch never mutates the active transfer's `entries` or `destination`.
    composer_draft_entries: Vec<SourceEntry>,
    composer_draft_destination: String,
    /// Sheet-local layout the composer's legacy form/list/rail are drawn and hit-tested with.
    composer_layout: Layout,
    /// Startup layer is on screen.
    startup_preparing: bool,
    startup_started: Instant,
    /// The window has produced its first frame, so the startup layer may leave.
    startup_frame_done: bool,
    /// Sunken surface brush shared by search, breadcrumb path, and inline filter EDITs.
    sunken_edit_brush: HBRUSH,
    /// Native EDIT that owns the search text.
    search_edit: HWND,
    /// Native EDIT used for direct breadcrumb path input (`Ctrl+L`).
    path_edit: HWND,
    /// Native EDIT used for per-pane inline filtering (`Ctrl+F`).
    filter_edit: HWND,
    search_query: String,
    search_open: bool,
    search_selected: i32,
    search_hits: Vec<crate::ui::search::SearchHit>,
    /// Rolling transfer-rate history for the sparkline.
    speed_samples: Vec<f32>,
    /// Transfers finished during this session (the History page reads only this).
    history_rows: Vec<FluentHistoryRow>,
    selected_history_row: i32,
    /// Volumes enumerated at startup and on a display/settings change.
    drives_cache: Vec<crate::platform::drives::DriveEntry>,
    /// Free bytes per drive letter, refreshed with [`MainWindow::refresh_drive_cache`].
    drive_free: HashMap<char, u64>,
    settings_view: HWND,
    settings_view_lang: Option<crate::ui::i18n::Language>,
    settings_view_dark: bool,
    transient_mounts: Vec<crate::core::remote::credentials::FtpSite>,
    saved_mounts_cache: Vec<crate::core::remote::credentials::FtpSite>,
    mount_scroll: usize,
    mount_statuses: HashMap<String, crate::ui::mounts::MountStatus>,
    browser_panes: [BrowserPaneState; 2],
    browser_active_pane: usize,
    browser_dual_pane: bool,
    browser_drag: Option<BrowserDragState>,
    show_hidden_files: bool,
    browser_split_ratio: f32,
    browser_splitter_dragging: bool,
    empty_drop_hover: bool,
    console_open: bool,
    console_lines: Arc<Vec<String>>,
    console_log_gen: u64,
    console_scroll: usize,
    site_ws: RemoteSiteWorkspaceState,
    lan_ws: LanWorkspaceState,

    /// Declared last on purpose: the engine is destroyed before the snapshot state it can call
    /// back into (UI-1).
    engine: Option<CopyEngine>,
}

impl MainWindow {
    /// Creates an unregistered window wrapper.
    pub fn new() -> Self {
        Self {
            instance: HINSTANCE::default(),
            hwnd: HWND(std::ptr::null_mut()),
            edit: HWND(std::ptr::null_mut()),
            edit_font: HFONT::default(),
            edit_brush: HBRUSH::default(),
            edit_subclassed: false,
            dpi: 96,
            menu_bar: HMENU::default(),
            app_menu: HMENU::default(),
            renderer: Renderer::new(),
            layout: Layout::default(),
            hovered: UiHit::None,
            pressed: UiHit::None,
            focused: UiHit::AddFiles,
            focus_visible: false,
            hovered_row: -1,
            focused_row: -1,
            mode_index: 0,
            mouse_tracking: false,
            rail_scroll_offset: 0.0,
            rail_scroll_target: 0.0,
            list_scroll_smooth: 0.0,
            list_scroll_target: 0.0,
            tooltip: HWND(std::ptr::null_mut()),
            tooltip_tool_added: false,
            tooltip_visible: false,
            last_mouse_pixel: POINT::default(),
            tooltip_text: String::new(),
            tooltip_measure: String::new(),
            tooltip_available: 0.0,
            tooltip_caption: false,
            tooltip_truncated: false,
            tooltip_measured: false,
            high_contrast: false,
            reduced_motion: false,
            theme_mode: ThemeMode::System,
            transfer_mode: crate::core::types::TransferMode::DiffSizeDate,
            cancel_pending: false,
            display_progress: 0.0,
            motion_active: false,
            motion_end_tick: 0,
            run_start_tick: 0,
            last_elapsed_seconds: 0,
            speed_display: crate::platform::speed::SpeedDisplay::Total,
            speed_sampler: crate::platform::speed::SpeedSampler::new(),
            last_info_update_tick: 0,
            entries: Vec::new(),
            entry_keys: HashSet::new(),
            entry_item_ids: Vec::new(),
            entry_states: Vec::new(),
            item_states: HashMap::new(),
            item_verified: HashMap::new(),
            item_id_to_source: HashMap::new(),
            last_failed_sources: Vec::new(),
            last_failure_reason: String::new(),
            active_error_expanded: false,
            item_id_to_entry: HashMap::new(),
            entry_counters: Vec::new(),
            filter_query: String::new(),
            filtered_indices: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            options: CopyOptions {
                workers: 0,
                verify: false,
                preserve_timestamps: true,
                preserve_attributes: true,
                preserve_acl: false,
                conflict: ConflictPolicy::Overwrite,
                ..CopyOptions::default()
            },
            destination: crate::net_transfer::engine::windows_downloads_dir()
                .to_string_lossy()
                .into_owned(),
            policy_index: 0,
            worker_setting: 0,
            destination_invalid: false,
            destination_error: String::new(),
            scroll_offset: 0,
            selection_anchor: -1,
            running: false,
            paused: false,
            current_kind: JobKind::Copy,
            engine_state: EngineState::Idle,
            progress: CopyProgress::default(),
            has_progress: false,
            result_text: String::new(),
            settings: Settings::default(),
            tray: TrayIcon::new(),
            app_icon: HICON::default(),
            taskbar_created_message: 0,
            tray_available: false,
            tray_hidden: false,
            exit_requested: false,
            settings_open: false,
            last_tray_update_tick: 0,
            cli_move_requested: false,
            cli_no_confirm_del: false,
            cli_no_confirm_ops: false,
            cli_confirm_every_time: false,
            cli_auto_close: false,
            cli_run_in_tray: false,
            scan_worker: None,
            scanning: false,
            pending_scan: None,
            run_slot: None,
            slot_wait_cancel: None,
            waiting_for_slot: false,
            shell_auto_start_pending: false,
            pending_shell_kind: JobKind::Copy,
            startup_update_check_done: false,
            unattended: false,
            unattended_job: None,
            unattended_finished: false,
            update_thread: None,
            update_running: Arc::new(AtomicBool::new(false)),
            update_job: None,
            update_manual: false,
            snapshot: Arc::new(SnapshotShared::new()),
            shutdown_timed_out: false,
            ui_exception: false,
            last_draw_result: windows::Win32::Foundation::S_FALSE,
            paint_count: 0,
            closing: false,
            self_test_mode: false,
            simulation_mode: false,
            fluent_sidebar_tab: TAB_TRANSFERS,
            settings_return_tab: TAB_TRANSFERS,
            sidebar_collapsed: false,
            sidebar_anim_t: 1.0,
            console_anim_t: 0.0,
            settings_anim_t: 0.0,
            settings_anim_opening: false,
            settings_anim_active: false,
            transfer_anim_phase: 0.0,
            clear_anim_active: false,
            clear_anim_t: 0.0,
            removing_rows: Vec::new(),
            history_clear_anim_active: false,
            history_clear_anim_t: 0.0,
            history_clear_mode: 0,
            history_removing_rows: Vec::new(),
            nav_pill_y: -1.0,
            page_anim_t: 1.0,
            cursor_x: -1000.0,
            cursor_y: -1000.0,
            cursor_inside: false,
            onboarding_open: false,
            onboarding_step: 0,
            onboarding_spotlight: theme::EMPTY_RECT,
            onboarding_pulse_phase: 0.0,
            sidebar_devices_scroll: 0,
            modal_kind: crate::ui::renderer::FluentModalKind::None,
            modal_hidden_children: Vec::new(),
            modal_anim_t: 1.0,
            modal_share_code: String::new(),
            modal_share_meta: String::new(),
            modal_share_status: String::new(),
            modal_share_copied: false,
            modal_share_qr: None,
            modal_share_skip_cache: false,
            modal_share_clipboard_sync: false,
            clipboard_listener_active: false,
            clipboard_echo_guard: crate::net_transfer::clipboard_portal::ClipboardEchoGuard::new(),
            modal_input_text: String::new(),
            modal_input_error: String::new(),
            last_sniffed_share_code: String::new(),
            modal_speed_mb: 0,
            modal_focused_btn: 0,
            settings_async_status: std::sync::Arc::new(std::sync::Mutex::new(None)),
            modal_about_specs: Vec::new(),
            modal_about_copied: false,
            modal_confirm_prompt: String::new(),
            pending_confirm_kind: None,
            confirmed_in_app: false,
            active_graph_expanded: false,
            pending_batches: std::collections::VecDeque::new(),
            next_batch_id: 1,
            wan_share_sender: None,
            wan_session_pending: false,
            wan_share_recv_cancel: None,
            wan_share_recv_clip_tx: None,
            web_remote: None,
            active_render_mode: None,
            hud_pos: None,
            hud_dragging: false,
            hud_drag_offset: (0.0, 0.0),
            last_motion_instant: Instant::now(),
            last_reveal_invalidate: Instant::now(),
            completion_flash_t: 0.0,
            high_res_timer_active: false,
            queue_scroll: 0,
            composer_open: false,
            lan_peer_drop_page_open: false,
            cached_system_dark: is_system_dark_mode(),
            drive_refresh_in_flight: Arc::new(AtomicBool::new(false)),
            d2d_settings: crate::ui::settings_view::SettingsViewState::default(),
            settings_inline_edit: HWND(std::ptr::null_mut()),
            composer_draft_entries: Vec::new(),
            composer_draft_destination: String::new(),
            composer_layout: Layout::default(),
            startup_preparing: false,
            startup_started: Instant::now(),
            startup_frame_done: false,
            sunken_edit_brush: HBRUSH::default(),
            search_edit: HWND(std::ptr::null_mut()),
            path_edit: HWND(std::ptr::null_mut()),
            filter_edit: HWND(std::ptr::null_mut()),
            search_query: String::new(),
            search_open: false,
            search_selected: 0,
            search_hits: Vec::new(),
            speed_samples: Vec::new(),
            history_rows: load_history_rows(),
            selected_history_row: -1,
            drives_cache: Vec::new(),
            drive_free: HashMap::new(),
            settings_view: HWND(std::ptr::null_mut()),
            settings_view_lang: None,
            settings_view_dark: false,
            transient_mounts: Vec::new(),
            saved_mounts_cache: crate::core::remote::credentials::load_sites(),
            mount_scroll: 0,
            mount_statuses: HashMap::new(),
            browser_panes: [BrowserPaneState::default(), BrowserPaneState::default()],
            browser_active_pane: 0,
            browser_dual_pane: false,
            browser_drag: None,
            show_hidden_files: false,
            browser_split_ratio: 0.5,
            browser_splitter_dragging: false,
            empty_drop_hover: false,
            console_open: false,
            console_lines: Arc::new(Vec::new()),
            console_log_gen: u64::MAX,
            console_scroll: 0,
            site_ws: RemoteSiteWorkspaceState::new(),
            lan_ws: LanWorkspaceState::new(),
            engine: Some(CopyEngine::new()),
        }
    }

    /// Registers the window class and creates the main window.
    ///
    /// Port of `MainWindow::Create`.
    pub fn create(&mut self, instance: HINSTANCE, show_command: i32) -> bool {
        self.instance = instance;
        if !self.renderer.initialize() {
            return false;
        }

        // SAFETY: LoadIconW has no preconditions; the icon is a shared module resource.
        let icon = unsafe { LoadIconW(instance, PCWSTR::from_raw(1 as *const u16)) }
            .or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
            .unwrap_or_default();
        self.app_icon = icon;

        let class_name = to_wide(CLASS_NAME);
        let window_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            // SAFETY: IDC_ARROW is a shared system cursor.
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hIcon: icon,
            hIconSm: icon,
            hbrBackground: HBRUSH::default(),
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: the class name buffer outlives the call; ERROR_CLASS_ALREADY_EXISTS is fine.
        unsafe {
            let _ = RegisterClassExW(&window_class);
        }

        let title_str = if crate::platform::license::is_pro_activated(&self.settings.license_key) {
            "SuperCopy Pro [Activated]"
        } else {
            "SuperCopy"
        };
        let title = to_wide(title_str);
        let self_ptr = self as *mut MainWindow as *const core::ffi::c_void;
        let screen_w = unsafe { windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN) }.max(960);
        let screen_h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN) }.max(640);
        let default_w = ((screen_w as f32 * 0.86) as i32).min(1140).max(900);
        let default_h = ((screen_h as f32 * 0.84) as i32).min(740).max(600);
        let init_w = if self.settings.window_w >= 880 { self.settings.window_w } else { default_w };
        let init_h = if self.settings.window_h >= 580 { self.settings.window_h } else { default_h };
        let init_x = if self.settings.window_x >= 0 { self.settings.window_x } else { ((screen_w - init_w) / 2).max(24) };
        let init_y = if self.settings.window_y >= 0 { self.settings.window_y } else { ((screen_h - init_h) / 2).max(24) };

        // SAFETY: the class/title strings outlive the call; the MainWindow box is stable.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(class_name.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                init_x,
                init_y,
                init_w,
                init_h,
                None,
                None,
                instance,
                Some(self_ptr),
            )
        };
        let Ok(hwnd) = hwnd else {
            return false;
        };

        // Host-key prompts from worker-thread SFTP transfers target this window.
        crate::ui::host_key::set_main_window(hwnd);
        crate::platform::toast::set_target_hwnd(hwnd.0 as isize);

        if self.settings.always_on_top {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
                );
            }
        }

        self.dpi = query_window_dpi(hwnd);
        self.renderer.on_dpi_changed(self.dpi, hwnd);
        self.update_edit_font();
        self.rebuild_edit_brush();
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        size_window_to_client_dip(hwnd, self.dpi, 800.0, 540.0, true);
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        // SAFETY: the window is live; showing and updating it performs the first paint.
        unsafe {
            let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(show_command));
            let _ = UpdateWindow(hwnd);
        }
        {
            let mut client = RECT::default();
            // SAFETY: the window is live; RECT is an out-parameter.
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
            }
        }
        // SAFETY: the window is live; the initial layout message is app-private.
        let _ = unsafe { PostMessageW(hwnd, MSG_INITIAL_LAYOUT, WPARAM(0), LPARAM(0)) };
        true
    }

    /// Runs the `GetMessage`/`DispatchMessage` loop; returns the process exit code.
    ///
    /// Port of `MainWindow::RunMessageLoop`.
    pub fn run_message_loop(&mut self) -> i32 {
        // SAFETY: the boxed `MainWindow` outlives the loop and every message is handled on this
        // (the UI) thread. The loop deliberately works through the raw pointer so no `&mut
        // MainWindow` is alive while `DispatchMessageW` re-enters `wnd_proc` or while a native
        // modal (whose loop dispatches this thread's messages) is running.
        unsafe { Self::message_loop(self as *mut MainWindow) }
    }

    /// The real message loop behind [`Self::run_message_loop`].
    ///
    /// # Safety
    /// `window` must point to the live, boxed `MainWindow` for the duration of the loop.
    unsafe fn message_loop(window: *mut MainWindow) -> i32 {
        let mut message = MSG::default();
        // SAFETY: see this function's contract; `message` is a live out-parameter.
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            // Short borrow: ends before dispatch.
            let (tab, settings_view) = unsafe { ((*window).fluent_sidebar_tab, (*window).settings_view) };
            if tab == TAB_SETTINGS
                && !settings_view.is_invalid()
                && unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(settings_view) }.as_bool()
            {
                if crate::ui::settings_dialog::preprocess_embedded_message(
                    settings_view,
                    &mut message,
                ) {
                    continue;
                }
                if unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsDialogMessageW(
                        settings_view,
                        &message,
                    )
                }
                .as_bool()
                {
                    continue;
                }
            }
            // SAFETY: standard dispatch of the live message.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            // No window procedure is active now (we are back in the message loop), so a native
            // modal may run its own nested loop here safely. Creating it from inside `wnd_proc`
            // was the P2P-completion crash: the modal's loop re-entered the main window while a
            // `&mut MainWindow` frame was suspended, and USER32 aborted in a wndproc callback.
            // SAFETY: `present_p2p_received_dialog_raw` takes short borrows only.
            let pending = unsafe { (*window).lan_ws.pending_received_dialog.take() };
            if let Some((recv_dir, items, verified)) = pending {
                unsafe {
                    Self::present_p2p_received_dialog_raw(window, recv_dir, items, verified);
                }
            }
        }
        message.wParam.0 as i32
    }

    /// Presents the queued P2P "Files Received" summary from the message loop.
    ///
    /// Only short raw-pointer borrows are taken before and after the modal call, so no
    /// `&mut MainWindow` is suspended while the modal's nested loop dispatches this thread's
    /// messages (including `MSG_LAN_EVENT` and the motion timer).
    ///
    /// # Safety
    /// `window` must point to the live `MainWindow` and be called from the UI thread.
    unsafe fn present_p2p_received_dialog_raw(
        window: *mut MainWindow,
        recv_dir: std::path::PathBuf,
        items: Vec<std::path::PathBuf>,
        verified: bool,
    ) {
        let (hwnd, is_dark, dpi) = unsafe { ((*window).hwnd, (*window).is_dark(), (*window).dpi) };
        if hwnd.is_invalid() || unsafe { (*window).lan_ws.received_dialog_open } {
            return;
        }
        let was_animating = unsafe { (*window).motion_active };
        unsafe {
            (*window).lan_ws.received_dialog_open = true;
            // The main window is disabled behind the modal: stop its animation timer so the
            // nested loop is not flooded with 16–33 ms WM_TIMER paints while the dialog is up.
            (*window).stop_motion();
        }
        crate::ui::whats_new_dialog::show_p2p_received_dialog(
            hwnd, &recv_dir, &items, verified, is_dark, dpi,
        );
        unsafe {
            (*window).lan_ws.received_dialog_open = false;
            if was_animating {
                // Resume the interrupted Fluent animation instead of leaving it frozen mid-way.
                (*window).start_motion(240);
            }
            (*window).invalidate();
        }
    }

    /// Queues the "Files Received" summary shown at the end of a LAN or WAN receive.
    ///
    /// This is the single completion entry point for both transports: `LanEvent::TransferFinished`
    /// (LAN) and `ShareCodeEvent::BatchDone` (WAN) must call this instead of opening a window. The
    /// payload is presented by [`Self::message_loop`] after `DispatchMessageW` returns, i.e. never
    /// from inside a window procedure, and overlapping completions merge into one pending list.
    fn queue_p2p_received_dialog(
        &mut self,
        recv_dir: std::path::PathBuf,
        items: Vec<std::path::PathBuf>,
        verified: bool,
    ) {
        if self.hwnd.is_invalid() {
            return;
        }
        merge_pending_received(
            &mut self.lan_ws.pending_received_dialog,
            recv_dir,
            items,
            verified,
        );
        self.invalidate();
    }

    /// Leaves the "peer connected / live transfer" state after the remote side disconnects.
    ///
    /// The hosted share-code session is deliberately kept alive (the persistent code stays valid
    /// for a reconnect and the red "Stop Sharing" button still stops the hosting session), but the
    /// source must not keep pretending a friend is connected: the live panel, the connected drop
    /// page and the frozen progress are cleared and the translated waiting status is shown.
    fn on_peer_disconnected(&mut self) {
        self.lan_peer_drop_page_open = false;
        let ws = &mut self.lan_ws;
        ws.p2p_live = false;
        ws.transfer_active = false;
        ws.p2p_peer_name.clear();
        ws.p2p_current_item.clear();
        ws.transfer_speed_text.clear();
        ws.transfer_eta_text.clear();
        ws.session_transport_mode = None;
        // Never downgrade a finished/failed transfer card: the user still needs the result.
        if !matches!(
            ws.phase,
            crate::ui::renderer::P2pPhase::Completed | crate::ui::renderer::P2pPhase::Error
        ) {
            ws.phase = crate::ui::renderer::P2pPhase::WaitingForCode;
            ws.transfer_progress01 = 0.0;
        }
        ws.transfer_status_text =
            crate::ui::i18n::tf("share.status.peer_disconnected").to_string();
        self.update_workspace_edits_position();
        self.invalidate();
    }

    /// Headless self-test: pumps the real window, exercises resize/re-create/DPI/close and
    /// optionally drives the real AddPaths/StartOperation copy path, capturing the source before the
    /// transfer and verifying the destination byte-for-byte against that capture (the C++ hashes with
    /// SHA-256 up front; this port keeps the bytes so the Move path verifies too). Returns false on
    /// any renderer/engine/quit failure.
    ///
    /// Port of `MainWindow::RunSelfTest`.
    pub fn run_self_test(
        &mut self,
        copy_source: Option<&str>,
        copy_destination: Option<&str>,
    ) -> bool {
        if self.hwnd.is_invalid() {
            return false;
        }
        self.self_test_mode = true;
        self.paint_count = 0;
        self.last_draw_result = windows::Win32::Foundation::S_FALSE;
        // A headless run must not be covered by the startup layer.
        self.end_startup();
        // SAFETY: the window is live; show it and force a paint.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            let _ = InvalidateRect(self.hwnd, None, BOOL(0));
            let _ = UpdateWindow(self.hwnd);
        }

        let mut quit_received = false;
        let mut quit_code = 0;
        let pump_for = |window: &mut MainWindow, quit: &mut bool, code: &mut i32, ms: u64| {
            // Work through the raw pointer so the deferred native modal below can run its nested
            // loop without a `&mut MainWindow` being touched concurrently.
            let window = window as *mut MainWindow;
            let deadline = Instant::now() + Duration::from_millis(ms);
            let mut message = MSG::default();
            while Instant::now() < deadline && !*quit {
                // SAFETY: the standard peek loop; `message` is a live out-parameter.
                unsafe {
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        if message.message == WM_QUIT {
                            *quit = true;
                            *code = message.wParam.0 as i32;
                            return;
                        }
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                        // Same drain as `message_loop`: present queued summaries outside any
                        // window procedure.
                        let pending = (*window).lan_ws.pending_received_dialog.take();
                        if let Some((recv_dir, items, verified)) = pending {
                            MainWindow::present_p2p_received_dialog_raw(
                                window, recv_dir, items, verified,
                            );
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let mut ok = true;
        let require = |condition: bool, ok: &mut bool| {
            if !condition {
                *ok = false;
            }
        };

        // 1. Initial frame must be a fully successful draw (not a skipped S_FALSE).
        pump_for(self, &mut quit_received, &mut quit_code, 120);
        require(
            self.last_draw_result == windows::Win32::Foundation::S_OK,
            &mut ok,
        );
        require(self.paint_count >= 1, &mut ok);

        // 1a. Command-line switch parsing/application: the shell Delete/Paste/Move verbs' flags.
        require(self_test_command_line_switches(), &mut ok);

        // 1b. Settings persistence roundtrip through the real file API (temp location only).
        let settings_ok = {
            // Prefer a workspace-local directory: some locked-down sessions restrict %TEMP%
            // ACLs, which would make this persistence probe fail for environmental reasons.
            let local = std::env::current_dir()
                .map(|dir| dir.join("target").join("selftest-settings"))
                .unwrap_or_else(|_| std::env::temp_dir());
            let directory = local.join(format!("run-{}", std::process::id()));
            let settings_file = directory.join("settings.json");
            let _ = std::fs::create_dir_all(&directory);
            let mut probe = Settings::defaults();
            probe.workers = 5;
            probe.verify_by_default = true;
            probe.close_to_tray = true;
            probe.minimize_to_tray = true;
            probe.default_conflict_policy = ConflictPolicy::Rename;
            probe.log_path = "C:\\selftest\\supercopy.log".to_owned();
            let saved = probe.save_to_file(&settings_file.to_string_lossy()).is_ok();
            let loaded = Settings::load_from_file(&settings_file.to_string_lossy()).ok();
            let roundtrip = loaded
                .as_ref()
                .map(|loaded| {
                    loaded.workers == probe.workers
                        && loaded.verify_by_default == probe.verify_by_default
                        && loaded.close_to_tray == probe.close_to_tray
                        && loaded.minimize_to_tray == probe.minimize_to_tray
                        && loaded.default_conflict_policy == probe.default_conflict_policy
                        && loaded.log_path == probe.log_path
                })
                .unwrap_or(false);
            let _ = std::fs::remove_file(&settings_file);
            let _ = std::fs::remove_dir(&directory);
            saved && roundtrip
        };
        require(settings_ok, &mut ok);

        // 1c. Tray initialization: add/modify/delete a probe icon through Shell_NotifyIconW.
        // The notification area can be unavailable (locked-down session, shell restart, RDP);
        // in that case the app degrades gracefully and the tray assertions are skipped.
        let shell_present = shell_notification_area_available();
        if shell_present && self.tray_available {
            if !self.app_icon.is_invalid() {
                require(self.tray.self_test(self.hwnd, self.app_icon), &mut ok);
            } else {
                ok = false;
            }
        } else {
        }

        // 1d. Hide/show roundtrip and TaskbarCreated re-registration.
        if self.tray_available {
            self.hide_to_tray();
            // SAFETY: the window is live.
            require(!unsafe { IsWindowVisible(self.hwnd) }.as_bool(), &mut ok);
            self.show_from_tray();
            // SAFETY: the window is live.
            require(unsafe { IsWindowVisible(self.hwnd) }.as_bool(), &mut ok);
        }
        self.last_draw_result = windows::Win32::Foundation::S_FALSE;
        // SAFETY: the window is live; force a full repaint.
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, BOOL(1));
            let _ = UpdateWindow(self.hwnd);
        }
        pump_for(self, &mut quit_received, &mut quit_code, 80);
        require(
            self.last_draw_result == windows::Win32::Foundation::S_OK,
            &mut ok,
        );

        // Simulate Explorer restarting: the shell drops the icon, then broadcasts TaskbarCreated.
        if self.tray_available {
            self.tray.remove();
        }
        if self.taskbar_created_message != 0 {
            // SAFETY: the window is live; the message is the shell broadcast.
            unsafe {
                let _ = SendMessageW(
                    self.hwnd,
                    self.taskbar_created_message,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        } else {
            ok = false;
        }
        pump_for(self, &mut quit_received, &mut quit_code, 80);
        if shell_present && self.tray_available {
            require(self.tray.is_added(), &mut ok);
        }

        // 2. Exercise the WM_DPICHANGED path (same DPI, re-applied through the real handler).
        {
            let mut current = RECT::default();
            // SAFETY: the window is live; RECT is an out-parameter.
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut current);
                let _ = SendMessageW(
                    self.hwnd,
                    WM_DPICHANGED,
                    WPARAM((self.dpi as usize) << 16 | self.dpi as usize),
                    LPARAM(&mut current as *mut RECT as isize),
                );
                self.last_draw_result = windows::Win32::Foundation::S_FALSE;
                let _ = InvalidateRect(self.hwnd, None, BOOL(1));
                let _ = UpdateWindow(self.hwnd);
            }
        }
        pump_for(self, &mut quit_received, &mut quit_code, 100);
        require(
            self.last_draw_result == windows::Win32::Foundation::S_OK,
            &mut ok,
        );

        // 3. Loop resize + forced device-loss/recreate; every recreated frame must be S_OK.
        for cycle in 0..3 {
            fit_window_to_dip_size(
                self.hwnd,
                self.dpi,
                900 + cycle * 40,
                620 + cycle * 30,
                false,
            );
            self.last_draw_result = windows::Win32::Foundation::S_FALSE;
            // SAFETY: the window is live; force a full repaint.
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, BOOL(1));
                let _ = UpdateWindow(self.hwnd);
            }
            pump_for(self, &mut quit_received, &mut quit_code, 60);
            require(
                self.last_draw_result == windows::Win32::Foundation::S_OK,
                &mut ok,
            );

            self.renderer.release_device_resources();
            self.last_draw_result = windows::Win32::Foundation::S_FALSE;
            // SAFETY: the window is live; force a full repaint.
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, BOOL(1));
                let _ = UpdateWindow(self.hwnd);
            }
            pump_for(self, &mut quit_received, &mut quit_code, 60);
            require(
                self.last_draw_result == windows::Win32::Foundation::S_OK,
                &mut ok,
            );
            require(!self.renderer.has_error(), &mut ok);
        }

        // 3b. P2P "Files Received" summary: exercise the real completion path (queue -> message
        //     loop drain -> native modal) with concurrent main-window traffic. This is the exact
        //     shape that used to fault inside USER32 when the modal was created from `wnd_proc`.
        {
            let dialog_dir = crate::platform::diagnostics::log_dir()
                .join(format!("selftest-p2p-recv-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dialog_dir);
            let mut items = Vec::new();
            for index in 0..3u32 {
                let file = dialog_dir.join(format!("sample-{index}.bin"));
                let _ = std::fs::write(&file, vec![index as u8; 4096]);
                items.push(file);
            }
            // Bridge the modal's nested dispatch with real work: a motion timer tick and a LAN
            // event drain while the dialog is up.
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_TIMER, WPARAM(MOTION_TIMER_ID), LPARAM(0));
                let _ = PostMessageW(self.hwnd, MSG_LAN_EVENT, WPARAM(0), LPARAM(0));
            }
            let closer = std::thread::spawn(|| {
                for _ in 0..400 {
                    if crate::ui::fluent_dialog::post_close_to_active_modal() {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                false
            });
            self.lan_ws.pending_received_dialog =
                Some((dialog_dir.clone(), items, true));
            self.lan_ws.received_dialog_open = false;
            // The pump drains the payload exactly like `run_message_loop` does.
            pump_for(self, &mut quit_received, &mut quit_code, 1000);
            let closed = closer.join().unwrap_or(false);
            if !closed || self.lan_ws.received_dialog_open {
                fail_selftest(
                    "P2P received-files dialog did not open/close cleanly (crash-path probe)",
                    &mut ok,
                );
            } else {
                crate::platform::console::log_event("P2P-RECV-DIALOG", "ok");
            }
            self.lan_ws.pending_received_dialog = None;
            self.lan_ws.received_dialog_open = false;
            let _ = std::fs::remove_dir_all(&dialog_dir);
        }

        // 4. Optional real transfer through the UI path (mirrors MainWindow.cpp RunSelfTest
        //    848-891): the source is captured BEFORE the transfer starts, because a Move deletes
        //    it and a post-transfer comparison against the source path would always fail.
        let preloaded = !self.entries.is_empty();
        if let Some(copy_destination) = copy_destination {
            if preloaded || copy_source.is_some() {
                // The harness drives a Copy/Move; a Delete or Verify transfer mode (from a
                // persisted default mode or a `--delete`/`--selftest` combination) would delete or
                // skip the captured source instead of copying it.
                if self.transfer_mode.is_delete() || self.transfer_mode.is_verify() {
                    self.set_transfer_mode(crate::core::types::TransferMode::DiffSizeDate);
                }
                let mut primary_source = copy_source.unwrap_or("").to_owned();
                let mut transfer_kind = JobKind::Copy;
                if preloaded {
                    // Preloaded --sources: the transfer kind comes from --move (C++ lines 851-853).
                    primary_source = self.entries[0].path.clone();
                    transfer_kind = if self.cli_move_requested {
                        JobKind::Move
                    } else {
                        JobKind::Copy
                    };
                }

                // Capture size + content now: after a Move the source path no longer exists.
                match capture_file_bytes(&primary_source) {
                    Err(reason) => fail_selftest(&reason, &mut ok),
                    Ok(source_bytes) => {
                        let source_size = source_bytes.len() as u64;
                        self.destination = copy_destination.to_owned();
                        if !self.edit.is_invalid() {
                            let wide = to_wide(copy_destination);
                            // SAFETY: the EDIT and string are live.
                            unsafe {
                                let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                            }
                        }
                        if !preloaded {
                            self.add_paths(&[copy_source.unwrap_or("").to_owned()]);
                        }
                        self.start_operation(transfer_kind);

                        let deadline = Instant::now() + Duration::from_secs(20);
                        while Instant::now() < deadline && !quit_received && self.running {
                            pump_for(self, &mut quit_received, &mut quit_code, 20);
                        }
                        // Give the terminal snapshot a moment to be applied.
                        pump_for(self, &mut quit_received, &mut quit_code, 120);

                        if self.running {
                            fail_selftest("transfer did not finish within 20 s", &mut ok);
                        } else if self.engine_state != EngineState::Completed {
                            fail_selftest(
                                &format!(
                                    "engine did not complete: state {}",
                                    engine_state_text(self.engine_state)
                                ),
                                &mut ok,
                            );
                        } else {
                            let destination_file = path_utils::combine_path(
                                copy_destination,
                                &path_utils::get_file_name(&primary_source),
                            );
                            if !path_utils::file_exists(&destination_file) {
                                fail_selftest(
                                    &format!("destination missing: {destination_file}"),
                                    &mut ok,
                                );
                            } else if path_utils::get_file_size(&destination_file) != source_size {
                                fail_selftest(
                                    &format!(
                                        "size mismatch: source {source_size} bytes, destination {} bytes",
                                        path_utils::get_file_size(&destination_file)
                                    ),
                                    &mut ok,
                                );
                            } else {
                                match std::fs::read(&destination_file) {
                                    Ok(destination_bytes) if destination_bytes == source_bytes => {}
                                    Ok(_) => fail_selftest(
                                        "content mismatch: destination bytes differ from the captured source",
                                        &mut ok,
                                    ),
                                    Err(error) => fail_selftest(
                                        &format!(
                                            "destination unreadable: {destination_file}: {error}"
                                        ),
                                        &mut ok,
                                    ),
                                }
                            }
                            // Move deletes the source; Copy must leave it untouched.
                            match transfer_kind {
                                JobKind::Move => {
                                    if path_utils::file_exists(&primary_source) {
                                        fail_selftest(
                                            &format!(
                                                "source still present after move: {primary_source}"
                                            ),
                                            &mut ok,
                                        );
                                    }
                                }
                                JobKind::Copy => match capture_file_bytes(&primary_source) {
                                    Err(reason) => fail_selftest(
                                        &format!(
                                            "source missing or unreadable after copy: {reason}"
                                        ),
                                        &mut ok,
                                    ),
                                    Ok(after) if after != source_bytes => {
                                        fail_selftest("source changed after copy", &mut ok)
                                    }
                                    Ok(_) => {}
                                },
                            }
                        }
                    }
                }
                if preloaded {
                    require(
                        self.cli_move_requested == (transfer_kind == JobKind::Move),
                        &mut ok,
                    );
                }
            }
        }

        // 5. Close through the normal path and require the WM_QUIT to arrive.
        if !quit_received {
            // SAFETY: the window is live; WM_CLOSE runs the normal shutdown path.
            unsafe {
                let _ = SendMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        pump_for(self, &mut quit_received, &mut quit_code, 2000);
        require(quit_received, &mut ok);
        require(quit_code == 0, &mut ok);
        require(!self.shutdown_timed_out, &mut ok);
        require(!self.ui_exception, &mut ok);
        require(self.paint_count >= 3, &mut ok);
        require(!self.renderer.has_error(), &mut ok);
        ok
    }

    /// Stops the engine, destroys the window and releases resources.
    ///
    /// Port of `MainWindow::Shutdown`.
    pub fn shutdown(&mut self) {
        if !self.hwnd.is_invalid() {
            self.snapshot.post_target.store(0, Ordering::Release);
            self.snapshot.torn_down.store(true, Ordering::Release);
            let joined = self.stop_engine_bounded();
            if let Some(engine) = self.engine.as_mut() {
                engine.set_progress_callback(None);
                engine.set_item_status_callback(None);
                engine.set_conflict_callback(None);
                engine.set_state_change_callback(None);
            }
            // SAFETY: the window is live; destroying it releases children and the menu.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND(std::ptr::null_mut());
            if !joined {
                self.shutdown_timed_out = true;
            }
        }

        if self.shutdown_timed_out {
            // UI-1: never run the engine's joining destructor while a worker is still alive.
            if let Some(engine) = self.engine.take() {
                std::mem::forget(engine);
            }
            self.ui_exception = true;
        } else {
            self.engine = None;
        }

        if !self.edit_font.is_invalid() {
            // SAFETY: the font was created by CreateFontW and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.edit_font.0));
            }
            self.edit_font = HFONT::default();
        }
        if !self.edit_brush.is_invalid() {
            // SAFETY: the brush was created by CreateSolidBrush and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.edit_brush.0));
            }
            self.edit_brush = HBRUSH::default();
        }
        if !self.sunken_edit_brush.is_invalid() {
            // SAFETY: the brush was created by CreateSolidBrush and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.sunken_edit_brush.0));
            }
            self.sunken_edit_brush = HBRUSH::default();
        }
        self.edit = HWND(std::ptr::null_mut());
    }

    /// Test-only: makes the renderer fail every frame so `--selftest` can prove it exits non-zero.
    pub fn set_self_test_render_failure(&mut self, enabled: bool) {
        self.renderer.set_injected_failure(if enabled {
            windows::Win32::Foundation::E_FAIL
        } else {
            windows::Win32::Foundation::S_OK
        });
    }

    /// Explorer/CLI entry point: pre-populates the list from `--sources` and (for `--move`) drives
    /// the next transfer as a Move after the destination is chosen.
    pub fn preload_from_command_line(&mut self, sources: &[String], move_requested: bool) {
        self.cli_move_requested = move_requested;
        self.pending_shell_kind = if move_requested {
            JobKind::Move
        } else {
            JobKind::Copy
        };
        if sources.is_empty() {
            return;
        }
        self.add_paths(sources);
        self.shell_auto_start_pending = !self.entries.is_empty();
        if self.shell_auto_start_pending && !self.self_test_mode {
            // SAFETY: the window is live; ask for the destination once the pump runs.
            let _ =
                unsafe { PostMessageW(self.hwnd, MSG_BEGIN_SHELL_TRANSFER, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Reports a startup/CLI failure without a crash: status strip plus a tray balloon when the
    /// notification area is available. Unattended (`/job=`) runs log instead of notifying.
    pub fn report_launch_error(&mut self, message: &str) {
        self.set_status_text(message);
        if self.unattended {
            crate::platform::console::log_event("JOB", message);
            return;
        }
        if self.tray_available {
            let _ = self.tray.show_balloon("SuperCopy", message, true);
        }
    }

    /// Applies the command-line switches that used to be parsed and never read: `--delete`,
    /// `--no-confirm-del`, `--auto-close`, `--tray`, `--move-no-overwrite`, `--paste`,
    /// `--dest`, `--copy-mode`, `--no-confirm` and `--confirm`.
    ///
    /// Returns a display-ready error only for `--paste` without a destination or an unusable
    /// `--copy-mode`; every other switch is applied without failing. Callers report the error as a
    /// status line instead of crashing.
    pub fn apply_command_line_options(&mut self, options: &CommandLineOptions) -> Result<(), String> {
        use crate::core::types::TransferMode;

        if options.portable_mode {
            crate::platform::portable::set_portable_mode_override(true);
        }
        if !options.journal_path.trim().is_empty() {
            self.options.resume_journal_path = Some(options.journal_path.trim().to_string());
        }
        if !options.undo_log_path.trim().is_empty() {
            self.options.undo_log_path = Some(options.undo_log_path.trim().to_string());
        }

        if !options.destination.trim().is_empty() {
            let mut destination = options.destination.clone();
            // SuperPaste is also registered on files (`*`/`Directory` targets); there `%1` names
            // the clicked item, so paste into its parent folder like Explorer does.
            if path_utils::file_exists(&destination) {
                destination = path_utils::get_parent_directory(&destination);
            }
            self.set_destination(&destination);
        }
        if options.move_no_overwrite {
            // `--move-no-overwrite` starts a Move *and* selects the no-overwrite conflict policy;
            // setting only `move_requested` (the old behaviour) left the default overwrite in place.
            self.set_transfer_mode(TransferMode::MoveNoOverwrite);
        }
        if options.delete_requested {
            // Delete is a transfer mode, not a Copy: `start_operation` then takes the delete branch
            // and never asks for a destination.
            self.set_transfer_mode(TransferMode::DeleteAll);
        }

        // `--copy-mode` is the Integration page's "Shell right click Copy mode". It only applies to
        // a plain Copy: `--delete`/`--move` are explicit and must win, and a destructive or
        // unknown mode is refused instead of making the Copy verb dangerous.
        let mut copy_mode_error: Option<String> = None;
        let wanted_mode = options.copy_mode.trim();
        if !wanted_mode.is_empty()
            && !options.delete_requested
            && !options.move_requested
            && !options.move_no_overwrite
        {
            let resolved = TransferMode::ALL
                .iter()
                .copied()
                .find(|mode| mode.label().eq_ignore_ascii_case(wanted_mode));
            match resolved {
                Some(mode) if !mode.is_move() && !mode.is_delete() && !mode.is_verify() => {
                    self.set_transfer_mode(mode);
                }
                Some(mode) => {
                    copy_mode_error = Some(format!(
                        "The shell copy mode \"{}\" is destructive and was ignored; the selected mode was kept.",
                        mode.label()
                    ));
                }
                None => {
                    copy_mode_error = Some(format!(
                        "The shell copy mode \"{wanted_mode}\" is not a known transfer mode; the selected mode was kept."
                    ));
                }
            }
        }

        // The delete suppression is only meaningful with --delete (sync-mode confirmations stay
        // armed); `--no-confirm` covers the Copy/Move/Paste verbs the Integration page registers.
        self.cli_no_confirm_del = options.no_confirm_del && options.delete_requested;
        self.cli_no_confirm_ops = options.no_confirm;
        self.cli_confirm_every_time = options.confirm_every_time;
        self.cli_auto_close = options.auto_close;
        self.cli_run_in_tray = options.run_in_tray;
        if options.paste_requested && options.destination.trim().is_empty() {
            return Err(
                "Paste needs a destination folder. The SuperPaste verb passes --dest <folder>."
                    .to_owned(),
            );
        }
        if let Some(error) = copy_mode_error {
            return Err(error);
        }
        Ok(())
    }

    /// `--tray`: start in the notification area instead of showing the main window.
    ///
    /// When the shell notification area is unavailable the window stays visible and the status
    /// line says why, instead of hiding the only UI.
    pub fn start_in_tray(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        if self.tray_available {
            // SAFETY: the window is live.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.tray_hidden = true;
            self.update_tray_text();
        } else {
            self.tray_hidden = false;
            // SAFETY: the window is live.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            }
            self.set_status_text("Tray icon unavailable; showing the window instead.");
        }
    }

    /// `--paste`: fills the source list from the clipboard `CF_HDROP` file list (the Explorer
    /// SuperPaste verb) and starts the Copy into the already-applied `--dest` folder.
    ///
    /// A clipboard without files, or one that cannot be opened, is an honest error, never a crash.
    pub fn preload_from_clipboard(&mut self) -> Result<(), String> {
        let paths = clipboard_file_list(self.hwnd)?;
        if paths.is_empty() {
            return Err("The clipboard does not contain any files to paste.".to_owned());
        }
        self.pending_shell_kind = JobKind::Copy;
        let before = self.entries.len();
        self.add_paths(&paths);
        if self.entries.len() == before {
            return Err(
                "Nothing on the clipboard could be pasted (the files may have been moved or deleted)."
                    .to_owned(),
            );
        }
        // Paste is a Copy: a persisted default mode of Delete/Verify/Move must not make it
        // destructive. Non-destructive copy modes from the user's settings are kept.
        if self.transfer_mode.is_delete()
            || self.transfer_mode.is_verify()
            || self.transfer_mode.is_move()
        {
            self.set_transfer_mode(crate::core::types::TransferMode::DiffSizeDate);
        }
        self.shell_auto_start_pending = true;
        if !self.self_test_mode {
            // SAFETY: the window is live; ask for the transfer once the pump runs.
            let _ =
                unsafe { PostMessageW(self.hwnd, MSG_BEGIN_SHELL_TRANSFER, WPARAM(0), LPARAM(0)) };
        }
        Ok(())
    }

    /// Records a display-ready status line (the status strip text).
    pub fn set_status_text(&mut self, message: &str) {
        self.result_text = crate::core::remote::mask_url_password(message);
        self.invalidate();
    }

    /// Marks this process as a headless `/job=` run before the window is created.
    pub fn set_unattended_mode(&mut self, enabled: bool) {
        self.unattended = enabled;
    }

    /// True when the current process is an unattended `/job=` run (inspection/test hook).
    pub fn unattended_for_test(&self) -> bool {
        self.unattended
    }

    /// Applies a named job to this run: sources, destination, transfer mode, filters, verify and
    /// the ACL/timestamp preservation flags.
    ///
    /// This is the `/job=<name>` path used by Task Scheduler: it validates everything up front so
    /// the unattended run can fail with an honest error instead of showing a picker/dialog.
    pub fn apply_job_definition(
        &mut self,
        job: &crate::platform::jobs::JobDefinition,
    ) -> Result<(), String> {
        crate::platform::jobs::validate_job_name(&job.name)?;
        let sources: Vec<String> = job
            .source
            .split([';', '\n', '\r'])
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        if sources.is_empty() {
            return Err(format!("The job '{}' has no source paths.", job.name));
        }
        let mode = crate::core::types::TransferMode::ALL
            .iter()
            .copied()
            .find(|mode| mode.label().eq_ignore_ascii_case(job.mode.trim()))
            .ok_or_else(|| {
                format!(
                    "The job '{}' has an unknown transfer mode: '{}'.",
                    job.name, job.mode
                )
            })?;
        let destination = job.destination.trim().to_owned();
        if !mode.is_delete() && destination.is_empty() {
            return Err(format!("The job '{}' has no destination folder.", job.name));
        }

        // The job owns the filter/verification/preservation settings for this run.
        self.settings.filter_include_files = job.include_filter.clone();
        self.settings.filter_exclude_files = job.exclude_filter.clone();
        self.settings.verify_by_default = job.verify;
        self.settings.preserve_acl = job.preserve_acl;
        self.settings.preserve_timestamps = job.preserve_timestamps;
        self.apply_settings_to_ui();
        self.options.verify = job.verify;
        self.options.preserve_acl = job.preserve_acl;
        self.options.preserve_timestamps = job.preserve_timestamps;

        self.clear_entries();
        self.set_transfer_mode(mode);
        if !destination.is_empty() {
            self.set_destination(&destination);
        }
        self.unattended_job = Some(job.clone());
        self.preload_from_command_line(&sources, mode.is_move());
        let _ = crate::platform::jobs::append_job_log(
            &job.name,
            &format!(
                "run started: mode={} sources={} dest=\"{}\" include=\"{}\" exclude=\"{}\" verify={} preserve_acl={} preserve_timestamps={}",
                mode.label(),
                sources.len(),
                destination,
                job.include_filter,
                job.exclude_filter,
                job.verify,
                job.preserve_acl,
                job.preserve_timestamps
            ),
        );
        Ok(())
    }

    /// `(verify, preserve_acl, preserve_timestamps, include_filter, exclude_filter)` after
    /// [`Self::apply_job_definition`] (test/inspection hook).
    pub fn applied_job_options_for_test(&self) -> (bool, bool, bool, String, String) {
        (
            self.options.verify,
            self.options.preserve_acl,
            self.options.preserve_timestamps,
            self.settings.filter_include_files.clone(),
            self.settings.filter_exclude_files.clone(),
        )
    }

    /// Finishes an unattended run: writes the job log, mirrors the line to the console and posts
    /// the process exit code through the message loop. No dialogs, no tray balloons, no sounds.
    fn finish_unattended(&mut self, code: i32, summary: &str) {
        if self.unattended_finished {
            return;
        }
        self.unattended_finished = true;
        let job_name = self
            .unattended_job
            .as_ref()
            .map(|job| job.name.clone())
            .unwrap_or_default();
        // The terminal state message can arrive before the final UI progress snapshot, so take the
        // counters from the engine's own terminal snapshot: its atomics are authoritative even when
        // the coalesced progress message has not been dispatched yet (F2, t13/t22).
        let engine_progress = if matches!(
            self.engine_state,
            EngineState::Completed | EngineState::Cancelled | EngineState::Failed
        ) {
            self.engine.as_ref().map(|engine| engine.progress())
        } else {
            None
        };
        let progress = engine_progress.as_ref().unwrap_or(&self.progress);
        let completed = if self.engine_state == EngineState::Completed
            && progress.failed_files == 0
        {
            progress.completed_files.max(progress.total_files)
        } else {
            progress.completed_files
        };
        let line = format!(
            "exit={code} {summary} completed={} failed={} skipped={} bytes={}/{} dest=\"{}\"",
            completed,
            progress.failed_files,
            progress.skipped_files,
            progress.completed_bytes,
            progress.total_bytes,
            self.destination
        );
        if !job_name.is_empty() {
            let _ = crate::platform::jobs::append_job_log(&job_name, &line);
        }
        crate::platform::console::log_event(
            "JOB",
            &if job_name.is_empty() {
                line.clone()
            } else {
                format!("{job_name}: {line}")
            },
        );
        self.result_text = format!("Job finished (exit {code}).");
        self.invalidate();
        // SAFETY: posts WM_QUIT with the process exit code for this thread's message loop.
        unsafe {
            PostQuitMessage(code);
        }
    }


    /// Number of list entries (test hook, mirrors `EntryCountForTest`).
    pub fn entry_count_for_test(&self) -> usize {
        self.entries.len()
    }

    /// Transfer mode test hook (used by the CLI/`--selftest` checks).
    pub fn transfer_mode_for_test(&self) -> crate::core::types::TransferMode {
        self.transfer_mode
    }

    /// Conflict policy test hook (used by the CLI/`--selftest` checks).
    pub fn conflict_policy_for_test(&self) -> ConflictPolicy {
        self.options.conflict
    }

    /// Destination test hook (used by the CLI/`--selftest` checks).
    pub fn destination_for_test(&self) -> &str {
        &self.destination
    }

    /// `(auto_close, tray_start, no_confirm_del)` test hook for the command-line switches.
    pub fn cli_switches_for_test(&self) -> (bool, bool, bool) {
        (self.cli_auto_close, self.cli_run_in_tray, self.cli_no_confirm_del)
    }

    /// `(no_confirm, confirm_every_time)` test hook for the shell confirmation switches that the
    /// Integration page puts on the Copy/Move/Paste verbs.
    pub fn cli_shell_confirm_switches_for_test(&self) -> (bool, bool) {
        (self.cli_no_confirm_ops, self.cli_confirm_every_time)
    }

    /// True when the CLI preload requested a Move (mirrors `MoveModeForTest`).
    pub fn move_mode_for_test(&self) -> bool {
        self.cli_move_requested
    }

    /// Sets the transfer mode directly from the Mode menu or a loaded job without clobbering
    /// `DeleteAll` or `VerifyOnly` back to `DiffSizeDate`.
    pub fn set_transfer_mode(&mut self, mode: crate::core::types::TransferMode) {
        use crate::core::types::TransferMode;
        self.transfer_mode = mode;
        self.options.transfer_mode = mode;
        if mode.is_move() {
            self.current_kind = JobKind::Move;
            self.mode_index = 1;
        } else {
            self.current_kind = JobKind::Copy;
            self.mode_index = 0;
        }
        match mode {
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite => {
                self.policy_index = 1;
                self.options.conflict = ConflictPolicy::Skip;
            }
            TransferMode::CopyOverwrite
            | TransferMode::MoveOverwrite
            | TransferMode::DiffSizeDate
            | TransferMode::DiffNewer
            | TransferMode::ExistSizeDate
            | TransferMode::ExistNewer
            | TransferMode::SyncSizeDate
            | TransferMode::SyncNewer => {
                if self.policy_index == 1 {
                    self.policy_index = 0;
                    self.options.conflict = ConflictPolicy::Overwrite;
                }
            }
            TransferMode::VerifyOnly => {
                self.options.verify = true;
            }
            TransferMode::DeleteAll => {}
        }
        self.update_edit_chrome();
        self.sync_transfer_mode_menu();
        self.invalidate();
    }

    /// Sets the transfer kind (Copy or Move) and synchronizes mode index.
    pub fn set_transfer_kind(&mut self, kind: JobKind) {
        use crate::core::types::TransferMode;
        self.current_kind = kind;
        self.mode_index = if kind == JobKind::Move { 1 } else { 0 };
        if kind == JobKind::Move {
            if !self.transfer_mode.is_move() {
                self.transfer_mode = if self.policy_index == 1 {
                    TransferMode::MoveNoOverwrite
                } else {
                    TransferMode::MoveOverwrite
                };
                self.options.transfer_mode = self.transfer_mode;
            }
        } else if self.transfer_mode.is_move() {
            self.transfer_mode =
                if self.transfer_mode == TransferMode::MoveNoOverwrite || self.policy_index == 1 {
                    TransferMode::DiffNoOverwrite
                } else {
                    TransferMode::DiffSizeDate
                };
            self.options.transfer_mode = self.transfer_mode;
        }
        self.sync_transfer_mode_menu();
        self.invalidate();
    }

    /// Returns the localized display name for a `TransferMode`.
    pub fn transfer_mode_display_name(mode: crate::core::types::TransferMode) -> &'static str {
        use crate::core::types::TransferMode;
        let key = match mode {
            TransferMode::DiffNoOverwrite => "mode.diff_no_overwrite",
            TransferMode::DiffSizeDate => "mode.diff_size_date",
            TransferMode::DiffNewer => "mode.diff_newer",
            TransferMode::CopyOverwrite => "mode.copy_overwrite",
            TransferMode::ExistSizeDate => "mode.exist_size_date",
            TransferMode::ExistNewer => "mode.exist_newer",
            TransferMode::SyncSizeDate => "mode.sync_size_date",
            TransferMode::SyncNewer => "mode.sync_newer",
            TransferMode::MoveOverwrite => "mode.move_overwrite",
            TransferMode::MoveNoOverwrite => "mode.move_no_overwrite",
            TransferMode::DeleteAll => "mode.delete_all",
            TransferMode::VerifyOnly => "mode.verify",
        };
        crate::ui::i18n::t(key)
    }

    fn sync_transfer_mode_menu(&self) {
        if self.menu_bar.is_invalid() {
            return;
        }
        let cur_mode_idx = crate::core::types::TransferMode::ALL
            .iter()
            .position(|&m| m == self.transfer_mode)
            .unwrap_or(1) as u32;
        unsafe {
            let _ = CheckMenuRadioItem(
                self.menu_bar,
                MENU_MODE_BASE,
                MENU_MODE_BASE + 11,
                MENU_MODE_BASE + cur_mode_idx,
                MF_BYCOMMAND.0,
            );
        }
    }

    /// Sets the destination path and updates the native EDIT control.
    pub fn set_destination(&mut self, dest: &str) {
        self.destination = dest.to_owned();
        self.destination_invalid = false;
        self.destination_error.clear();
        if !self.edit.is_invalid() {
            let wide = to_wide(dest);
            unsafe {
                let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
        self.invalidate();
    }

    /// Native window handle (null before `create`).
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// True when the renderer reported a failure.
    pub fn has_render_error(&self) -> bool {
        self.renderer.has_error()
    }

    /// Folds every failure flag into the process exit code (N5).
    pub fn shutdown_failure(&self) -> bool {
        self.shutdown_timed_out || self.ui_exception || self.renderer.has_error()
    }



    /// Current status-strip speed readout (empty while paused, scanning or finished).
    ///
    /// Honours `speedDisplayMode` + the three readout toggles, `decimalSpeedUnits` and the sampled
    /// source/destination rates; see `platform::speed` for the exact fallback rules.
    fn current_speed_text(&self) -> String {
        crate::platform::speed::status_speed_text(
            self.running && !self.scanning && !self.waiting_for_slot,
            self.paused,
            self.speed_display,
            &self.speed_sampler.current(),
            self.settings.decimal_speed_units,
            &crate::ui::i18n::t("speed.label.src"),
            &crate::ui::i18n::t("speed.label.dest"),
        )
    }





    /// Hit-tests a DIP point against the current layout.
    pub fn hit_test(&self, layout: &Layout, dip_x: f32, dip_y: f32) -> HitResult {
        hit_test_layout(self, layout, dip_x, dip_y)
    }

    /// Activates a hit region from mouse or keyboard input.
    pub fn activate_hit(&mut self, hit: UiHit, row: i32, keyboard: bool) {
        self.activate_hit_internal(hit, row, keyboard);
    }
}

impl Default for MainWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl RowSource for MainWindow {
    /// The virtualized list asks for one visible row; the renderer consumes this trait object.
    fn get_row(&self, index: usize, out: &mut RowView) {
        MainWindow::get_row(self, index, out);
    }
}

// ---------------------------------------------------------------------------------------------
// Window procedure
// ---------------------------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut self_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut MainWindow;
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE lparam is a live CREATESTRUCTW.
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        self_ptr = create.lpCreateParams as *mut MainWindow;
        // SAFETY: stores the pointer on the new window.
        unsafe {
            crate::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, self_ptr as isize);
        }
        if !self_ptr.is_null() {
            // SAFETY: the MainWindow box outlives the window.
            unsafe {
                (*self_ptr).hwnd = hwnd;
            }
        }
    }
    if self_ptr.is_null() {
        // SAFETY: forwards to the default window procedure.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: the pointer is the live MainWindow box owned by `run`.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        (*self_ptr).wnd_proc(hwnd, message, wparam, lparam)
    }));
    match result {
        Ok(result) => result,
        Err(_) => {
            // A throw escaped a window-procedure handler: record it and close through the normal
            // path so EndDraw/EndPaint and the engine shutdown still run (UI-15).
            // SAFETY: the pointer is the live MainWindow box.
            unsafe {
                (*self_ptr).on_unhandled_exception();
            }
            LRESULT(0)
        }
    }
}

impl MainWindow {
    fn wnd_proc(&mut self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if self.taskbar_created_message != 0 && message == self.taskbar_created_message {
            self.on_taskbar_created();
            return LRESULT(0);
        }
        if message == TRAY_MESSAGE {
            self.on_tray_message(lparam);
            return LRESULT(0);
        }
        match message {
            WM_NCCALCSIZE => self.on_nc_calc_size(wparam, lparam),
            WM_NCHITTEST => self.on_nc_hit_test(lparam),
            WM_CREATE => LRESULT(if self.on_create() { 0 } else { -1 }),
            WM_GETOBJECT => {
                // Custom-rendered content has no child HWNDs: expose an in-process IAccessible
                // snapshot (buttons, list rows, status) to MSAA/UIA clients.
                let snapshot = self.accessible_snapshot();
                // SAFETY: the caller passes the live WM_GETOBJECT wParam/lParam.
                if let Some(result) =
                    unsafe { crate::ui::accessibility::custom_wm_getobject(snapshot, wparam, lparam) }
                {
                    return result;
                }
                // SAFETY: fall back to the default handling for other object ids.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_DESTROY => {
                if self.clipboard_listener_active {
                    crate::net_transfer::clipboard_portal::unregister_clipboard_listener(hwnd);
                    self.clipboard_listener_active = false;
                }
                self.on_destroy();
                LRESULT(0)
            }
            0x031D /* WM_CLIPBOARDUPDATE */ => {
                if self.modal_share_clipboard_sync {
                    self.push_local_clipboard_to_wan_peer(false);
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DefWindowProcW(hwnd, message, wparam, lparam)
                }
            }
            WM_PAINT => {
                self.on_paint();
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                self.on_size(
                    loword(lparam.0 as usize) as i32,
                    hiword(lparam.0 as usize) as i32,
                );
                LRESULT(0)
            }
            WM_MOVE => {
                // The settings window is an owned popup, so it has to follow the shell.
                if self.fluent_sidebar_tab == TAB_SETTINGS {
                    self.position_settings_view(false);
                }
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGED => {
                if self.fluent_sidebar_tab == TAB_SETTINGS {
                    self.position_settings_view(false);
                }
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_DPICHANGED => {
                let new_dpi = hiword(wparam.0) as u32;
                // SAFETY: WM_DPICHANGED lparam is a live suggested RECT.
                let suggested = unsafe { *(lparam.0 as *const RECT) };
                self.on_dpi_changed(new_dpi, suggested);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                self.on_setting_change();
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                // SAFETY: WM_GETMINMAXINFO lparam is a live MINMAXINFO.
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let (minimum_width, minimum_height) = minimum_window_size(
                    hwnd,
                    if self.dpi == 0 {
                        query_window_dpi(hwnd)
                    } else {
                        self.dpi
                    },
                );
                info.ptMinTrackSize.x = minimum_width;
                info.ptMinTrackSize.y = minimum_height;
                LRESULT(0)
            }
            WM_CLOSE => {
                self.on_close();
                LRESULT(0)
            }
            WM_SYSCOMMAND => {
                if (wparam.0 & 0xFFF0) == SC_MINIMIZE as usize
                    && self.settings.minimize_to_tray
                    && self.tray_available
                    && !self.self_test_mode
                {
                    self.hide_to_tray();
                    return LRESULT(0);
                }
                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_COMMAND => {
                self.on_command(loword(wparam.0) as i32, hiword(wparam.0));
                LRESULT(0)
            }
            WM_DROPFILES => {
                self.on_drop_files(HDROP(wparam.0 as *mut core::ffi::c_void));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let pt = POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                };
                if self.settings.developer_mode && self.modal_kind == crate::ui::renderer::FluentModalKind::None {
                    let dip = self.renderer.pixel_to_dip(pt);
                    let hud_rc = Renderer::developer_hud_rect(&self.layout, self.hud_pos);
                    if theme::contains(hud_rc, dip.x, dip.y) {
                        self.hud_dragging = true;
                        self.hud_drag_offset = (dip.x - hud_rc.left, dip.y - hud_rc.top);
                        unsafe {
                            let _ = SetCapture(self.hwnd);
                        }
                        return LRESULT(0);
                    }
                }
                self.on_left_button_down(pt);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let pt = POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                };
                let dip = self.renderer.pixel_to_dip(pt);
                let layout = self.layout.clone();
                let hit = hit_test_layout(self, &layout, dip.x, dip.y);
                match hit.hit {
                    UiHit::BrowserSplitter => {
                        if self.browser_dual_pane {
                            self.browser_split_ratio = 0.5;
                            self.compute_layout_internal();
                            self.update_browser_edits_position();
                            self.invalidate();
                        }
                    }
                    UiHit::BrowserPaneRow(pane, idx) => self.browser_activate_row_in_pane(pane, idx),
                    UiHit::BrowserRow(idx) => {
                        let pane = self.active_browser_pane();
                        self.browser_activate_row_in_pane(pane, idx);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if self.hud_dragging {
                    self.hud_dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return LRESULT(0);
                }
                if self.fluent_sidebar_tab == TAB_SETTINGS
                    && (self.d2d_settings.active_scrub.is_some()
                        || self.d2d_settings.scrollbar_dragging
                        || self.d2d_settings.pressed_id.is_some())
                {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let action = self.d2d_settings.on_mouse_up(&mut self.settings);
                    self.handle_settings_action(action);
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                    return LRESULT(0);
                }
                self.on_left_button_up(POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                });
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                self.on_right_button_up(POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                });
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                unsafe {
                    let _ = KillTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID);
                }
                self.browser_drag = None;
                self.browser_splitter_dragging = false;
                self.hud_dragging = false;
                if self.pressed != UiHit::None {
                    self.pressed = UiHit::None;
                    self.invalidate();
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let pt = POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                };
                if self.hud_dragging {
                    let dip = self.renderer.pixel_to_dip(pt);
                    self.hud_pos = Some((
                        dip.x - self.hud_drag_offset.0,
                        dip.y - self.hud_drag_offset.1,
                    ));
                    self.invalidate();
                    return LRESULT(0);
                }
                self.on_mouse_move(pt);
                LRESULT(0)
            }
            WM_MOUSELEAVE_MESSAGE => {
                self.on_mouse_leave();
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if loword(lparam.0 as usize) as u32 == HTCLIENT {
                    // SAFETY: GetMessagePos returns the message-time cursor position.
                    let position = unsafe { GetMessagePos() };
                    let mut client = POINT {
                        x: signed_x(position as isize),
                        y: signed_y(position as isize),
                    };
                    // SAFETY: the window is live; the point is converted in place.
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut client);
                    }
                    let dip = self.renderer.pixel_to_dip(client);
                    let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);
                    let is_disabled_lan = self.fluent_sidebar_tab == TAB_LAN_TRANSFER
                        && match hit.hit {
                            UiHit::LanSend | UiHit::LanClearFiles => {
                                self.lan_ws.transfer_active || self.lan_ws.queued_paths.is_empty()
                            }
                            UiHit::LanAddFiles
                            | UiHit::LanAddFolder
                            | UiHit::LanToggleMode
                            | UiHit::LanRefreshNetwork => self.lan_ws.transfer_active,
                            _ => false,
                        };
                    // SAFETY: LoadCursorW returns a shared system cursor.
                    let cursor_id = if self.browser_splitter_dragging
                        || hit.hit == UiHit::BrowserSplitter
                    {
                        IDC_SIZEWE
                    } else if is_disabled_lan {
                        IDC_NO
                    } else if hit.hit == UiHit::LanDestPath {
                        IDC_ARROW
                    } else if hit.hit != UiHit::None {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    };
                    let cursor = unsafe { LoadCursorW(None, cursor_id) }.unwrap_or_default();
                    // SAFETY: setting the cursor for this message is safe.
                    unsafe {
                        let _ = SetCursor(cursor);
                    }
                    return LRESULT(1);
                }
                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_SETFOCUS => {
                self.invalidate();
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                self.hide_tooltip();
                self.focus_visible = false;
                self.pressed = UiHit::None;
                self.browser_drag = None;
                self.invalidate();
                LRESULT(0)
            }
            WM_ACTIVATEAPP => {
                if wparam.0 == 0 {
                    self.hide_tooltip();
                } else {
                    self.try_sniff_clipboard_share_code(true);
                }
                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_ENTERMENULOOP => {
                self.hide_tooltip();
                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_MOUSEWHEEL => {
                let mut screen = POINT {
                    x: signed_x(lparam.0),
                    y: signed_y(lparam.0),
                };
                // SAFETY: the window is live; the point is converted in place.
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut screen);
                }
                self.on_mouse_wheel(screen, hiword(wparam.0) as i16 as i32);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                self.on_key_down(wparam.0 as u32);
                LRESULT(0)
            }
            WM_CHAR => {
                if self.modal_kind != crate::ui::renderer::FluentModalKind::None {
                    self.on_modal_char(wparam.0 as u32);
                }
                LRESULT(0)
            }
            m if m == WM_APP + 61 => {
                // Elevated UAC firewall fix finished — refresh, or explain precisely why not.
                let outcome = crate::net_transfer::firewall::ElevationOutcome::from_message(
                    wparam.0,
                    lparam.0 as isize,
                );
                match outcome {
                    crate::net_transfer::firewall::ElevationOutcome::Applied => {
                        if let Some(ref svc) = self.lan_ws.service {
                            svc.refresh_firewall_status();
                        } else {
                            self.lan_ws.firewall =
                                crate::net_transfer::firewall::check_inbound_firewall_status_for_port(
                                    self.lan_ws.active_port,
                                );
                            self.invalidate();
                        }
                        // The fix also authorized the share-code port: drop its warning if it is
                        // gone, so the modal stops claiming the firewall blocks it.
                        if let Some(port) = self.wan_share_sender.as_ref().map(|handle| handle.port) {
                            let allowed = crate::net_transfer::firewall::check_inbound_firewall_status_for_port(port).allowed;
                            if allowed {
                                let warning = fill_template(
                                    crate::ui::i18n::t("share.status.firewall_blocked"),
                                    &[port.to_string()],
                                );
                                if self.modal_share_status.contains(&warning) {
                                    self.modal_share_status = self
                                        .modal_share_status
                                        .replace(&warning, "")
                                        .trim()
                                        .to_string();
                                }
                            }
                            self.invalidate();
                        }
                    }
                    crate::net_transfer::firewall::ElevationOutcome::Failed(code) => {
                        let code_s = code.to_string();
                        self.lan_ws.firewall.detail = crate::ui::i18n::fill_template(
                            crate::ui::i18n::tf("lan.firewall.error_code"),
                            &[
                                outcome.failure_hint(),
                                &code_s,
                                crate::net_transfer::firewall::MANUAL_FIREWALL_HINT,
                            ],
                        );
                        self.invalidate();
                    }
                    other => {
                        self.lan_ws.firewall.detail = format!(
                            "{}\n\n{}",
                            other.failure_hint(),
                            crate::net_transfer::firewall::MANUAL_FIREWALL_HINT
                        );
                        self.invalidate();
                    }
                }
                LRESULT(0)
            }
            x if x == WM_APP + 60 => {
                if let Ok(mut guard) = self.settings_async_status.lock() {
                    if let Some((status_opt, cf_dl_opt, cf_detail_opt)) = guard.take() {
                        if let Some(msg) = status_opt {
                            self.d2d_settings.status_text = msg;
                        }
                        if let Some(dl) = cf_dl_opt {
                            self.d2d_settings.cf_downloading = dl;
                        }
                        if let Some(detail) = cf_detail_opt {
                            self.d2d_settings.cf_status_detail = detail;
                        }
                        if !self.d2d_settings.cf_downloading {
                            self.d2d_settings.cf_installed_path =
                                crate::net_transfer::tunnel::find_cloudflared_binary()
                                    .map(|p| p.display().to_string());
                        }
                        self.d2d_settings
                            .build_snapshot(self.layout.client, &self.settings);
                        self.invalidate();
                    }
                }
                LRESULT(0)
            }
            WM_DEVICECHANGE_MSG => {
                // Instant USB / external SSD plug & unplug detection (async off UI thread so a
                // stalled cloud/network filter driver can never freeze WndProc).
                self.refresh_drive_cache();
                LRESULT(1)
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let ctrl = HWND(lparam.0 as *mut core::ffi::c_void);
                let is_sunken = ctrl != self.edit;
                let dark = self.is_dark();
                let disabled = !ctrl.is_invalid()
                    && !unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(ctrl) }
                        .as_bool();
                // SAFETY: the DC is live for the message.
                unsafe {
                    if self.high_contrast {
                        SetTextColor(dc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                        SetBkColor(dc, COLORREF(GetSysColor(COLOR_WINDOW)));
                    } else if dark {
                        SetTextColor(
                            dc,
                            to_color_ref(if disabled {
                                theme::dark::K_TEXT_SECONDARY
                            } else {
                                theme::dark::K_TEXT_PRIMARY
                            }),
                        );
                        SetBkColor(
                            dc,
                            to_color_ref(if is_sunken {
                                theme::dark::K_SURFACE_SUNKEN
                            } else {
                                theme::dark::K_SURFACE
                            }),
                        );
                    } else {
                        SetTextColor(
                            dc,
                            to_color_ref(if disabled {
                                theme::K_TEXT_SECONDARY
                            } else {
                                theme::K_TEXT_PRIMARY
                            }),
                        );
                        SetBkColor(
                            dc,
                            to_color_ref(if is_sunken {
                                theme::K_SURFACE_SUNKEN
                            } else {
                                theme::K_SURFACE
                            }),
                        );
                    }
                }
                let brush = if is_sunken && !self.sunken_edit_brush.is_invalid() {
                    self.sunken_edit_brush
                } else {
                    self.edit_brush
                };
                LRESULT(brush.0 as isize)
            }
            MSG_PROGRESS => {
                self.on_snapshot_progress();
                LRESULT(0)
            }
            MSG_ITEM => {
                self.on_snapshot_item();
                LRESULT(0)
            }
            MSG_STATE => {
                self.on_snapshot_state();
                LRESULT(0)
            }
            MSG_INITIAL_LAYOUT => {
                self.on_initial_layout();
                LRESULT(0)
            }
            MSG_OPEN_SETTINGS => {
                self.open_settings();
                LRESULT(0)
            }
            WM_COPYDATA => {
                let cds_ptr = lparam.0 as *const COPYDATASTRUCT;
                if !cds_ptr.is_null() {
                    let cds = unsafe { &*cds_ptr };
                    if cds.dwData == COPYDATA_ENQUEUE_BATCH
                        && !cds.lpData.is_null()
                        && cds.cbData > 0
                    {
                        let bytes = unsafe {
                            std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                        };
                        if let Ok(text) = std::str::from_utf8(bytes) {
                            let mut lines = text.lines();
                            let kind_str = lines.next().unwrap_or("COPY");
                            let dest = lines.next().unwrap_or("").trim().to_owned();
                            let sources: Vec<String> = lines
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect();
                            if !sources.is_empty() {
                                let is_move = kind_str.eq_ignore_ascii_case("MOVE");
                                let kind = if is_move { JobKind::Move } else { JobKind::Copy };
                                let mode = if is_move { TransferMode::MoveOverwrite } else { self.transfer_mode };
                                self.enqueue_transfer_batch(sources, dest, kind, mode);
                            }
                        }
                        return LRESULT(1);
                    }
                }
                LRESULT(0)
            }
            MSG_ACTIVATE_TAB => {
                let tab = wparam.0 as u8;
                unsafe {
                    if IsIconic(self.hwnd).as_bool() {
                        let _ = ShowWindow(self.hwnd, SW_RESTORE);
                    } else {
                        let _ = ShowWindow(self.hwnd, SW_SHOW);
                    }
                    let _ = SetForegroundWindow(self.hwnd);
                }
                if tab == TAB_SETTINGS {
                    self.open_settings();
                } else {
                    self.navigate_to(tab);
                }
                LRESULT(0)
            }
            MSG_BEGIN_SHELL_TRANSFER => {
                self.begin_shell_transfer();
                LRESULT(0)
            }
            MSG_UPDATE_RESULT => {
                self.on_update_result();
                LRESULT(0)
            }
            MSG_SCAN_PROGRESS => {
                self.on_scan_progress(wparam.0 as u64);
                LRESULT(0)
            }
            MSG_SCAN_FINISHED => {
                self.on_scan_finished();
                LRESULT(0)
            }
            MSG_EMBEDDED_SETTINGS_EVENT => {
                if wparam.0 == 1 {
                    let old_language = crate::ui::i18n::current_language();
                    let old_render_mode = self.settings.render_mode.clone();
                    if let Some(updated) = SettingsDialog::get_embedded_settings(self.settings_view) {
                        self.settings = updated;
                        // An issued share code keeps its port; the new setting applies next session.
                        if let Some(port) = self.wan_share_sender.as_ref().map(|handle| handle.port) {
                            if port != self.settings.lan_share_code_port {
                                self.modal_share_status = crate::ui::i18n::t(
                                    "share.status.port_changed_next_session",
                                )
                                .to_string();
                            }
                        }
                        self.theme_mode = match self.settings.theme_mode.as_str() {
                            "dark" => ThemeMode::Dark,
                            "light" => ThemeMode::Light,
                            _ => ThemeMode::System,
                        };
                        let dark_now = self.is_dark();
                        crate::ui::fluent_dialog::set_ui_dark_mode(dark_now);
                        update_window_dark_mode(self.hwnd, dark_now);
                        self.rebuild_edit_brush();
                        crate::ui::i18n::set_current_language(crate::ui::i18n::Language::from_code(&self.settings.language));
                        self.renderer.set_custom_font(
                            &self.settings.custom_font_name,
                            self.settings.custom_font_size,
                        );
                        let new_lan_cfg =
                            crate::net_transfer::udp_transport::LanTransferConfig::from_settings(
                                &self.settings,
                            );
                        if !self.lan_ws.transfer_active
                            && self.lan_ws.service.is_some()
                            && new_lan_cfg.base_port != self.lan_ws.active_port
                        {
                            let saved_receive_dir = self
                                .lan_ws
                                .service
                                .as_ref()
                                .map(|s| s.receive_dir());
                            // Drop old listener cleanly before re-binding the newly configured port.
                            self.lan_ws.service = None;
                            let svc = crate::net_transfer::engine::LanTransferService::start_with_config(
                                self.hwnd.0 as isize,
                                MSG_LAN_EVENT,
                                new_lan_cfg,
                            );
                            if let Some(dir) = saved_receive_dir {
                                svc.set_receive_dir(dir);
                            }
                            self.lan_ws.active_port = svc.active_port();
                            self.lan_ws.service = Some(svc);
                        } else if let Some(ref svc) = self.lan_ws.service {
                            svc.update_config(new_lan_cfg);
                        }
                        self.update_cue_banner();
                        self.create_menu_bar();
                        self.apply_settings_to_ui();
                        self.update_tray_text();
                        self.compute_layout_internal();
                        self.update_edit_position();
                        self.update_search_edit_position();
                        if old_language != crate::ui::i18n::current_language() {
                            self.close_settings_view_after_language_change();
                        } else {
                            self.rebuild_settings_view_if_stale();
                        }
                        self.invalidate();
                        if self.settings.render_mode != old_render_mode && !self.self_test_mode {
                            let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(
                                crate::ui::i18n::t("render_mode.restart.title"),
                                crate::ui::i18n::t("render_mode.restart.body"),
                            )
                            .button(crate::ui::i18n::t("render_mode.restart.later"), false)
                            .button(crate::ui::i18n::t("render_mode.restart.now"), true);
                            if crate::ui::fluent_dialog::show_fluent_message(
                                self.hwnd,
                                &spec,
                                self.is_dark(),
                                self.dpi,
                            ) == Some(1)
                            {
                                if let Ok(exe) = std::env::current_exe() {
                                    let _ = std::process::Command::new(exe).spawn();
                                    unsafe {
                                        let _ = DestroyWindow(self.hwnd);
                                    }
                                }
                            }
                        }
                    }
                } else if wparam.0 == 2 {
                    self.run_welcome_wizard();
                } else {
                    let return_tab = if self.settings_return_tab == TAB_SETTINGS {
                        TAB_TRANSFERS
                    } else {
                        self.settings_return_tab
                    };
                    self.navigate_to(return_tab);
                }
                LRESULT(0)
            }
            MSG_HOST_KEY_PROMPT => {
                // SAFETY: lparam is the `Box<Arc<SharedPrompt>>` posted by the host-key prompter;
                // this handler consumes it exactly once.
                unsafe { crate::ui::host_key::handle_prompt_message(hwnd, lparam) };
                LRESULT(0)
            }
            MSG_BROWSER_RESULT => {
                if lparam.0 != 0 {
                    // SAFETY: lparam is `Box::into_raw(Box<BrowserResultPayload>)` posted by the browser worker.
                    let payload = *unsafe { Box::from_raw(lparam.0 as *mut BrowserResultPayload) };
                    self.on_browser_result(payload);
                }
                LRESULT(0)
            }
            MSG_DRIVES_REFRESHED => {
                if lparam.0 != 0 {
                    // SAFETY: lparam is `Box::into_raw(Box<DriveRefreshPayload>)` posted by the drive worker.
                    let payload = unsafe { Box::from_raw(lparam.0 as *mut DriveRefreshPayload) };
                    self.drives_cache = payload.drives;
                    self.drive_free = payload.free;
                    self.d2d_settings.drive_entries = self.drives_cache.clone();
                    if self.fluent_sidebar_tab == TAB_SETTINGS {
                        self.d2d_settings
                            .build_snapshot(self.layout.client, &self.settings);
                    }
                    self.invalidate();
                }
                LRESULT(0)
            }
            MSG_BROWSER_OP_DONE => {
                if lparam.0 != 0 {
                    // SAFETY: lparam is `Box::into_raw(Box<BrowserOpPayload>)` posted by the browser op worker.
                    let payload = *unsafe { Box::from_raw(lparam.0 as *mut BrowserOpPayload) };
                    self.on_browser_op_done(payload);
                }
                LRESULT(0)
            }
            MSG_SITE_TEST_RESULT => {
                if lparam.0 != 0 {
                    let payload = *unsafe { Box::from_raw(lparam.0 as *mut SiteTestResultPayload) };
                    if payload.generation == self.site_ws.test_gen {
                        self.site_ws.testing = false;
                        self.site_ws.status_text = payload.message;
                        self.invalidate();
                    }
                }
                LRESULT(0)
            }
            crate::platform::toast::TOAST_ACTIVATED_MESSAGE => {
                unsafe {
                    let _ = ShowWindow(
                        self.hwnd,
                        windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                    );
                    let _ = SetForegroundWindow(self.hwnd);
                }
                LRESULT(0)
            }
            crate::platform::smb_discovery::WM_SMB_DISCOVERY_DONE => {
                if lparam.0 != 0 {
                    let hosts = *unsafe {
                        Box::from_raw(
                            lparam.0 as *mut Vec<crate::platform::smb_discovery::SmbHost>,
                        )
                    };
                    if wparam.0 == 1 {
                        self.site_ws.smb_hosts = hosts;
                        self.site_ws.smb_scanning = false;
                        self.invalidate();
                    } else if hosts.is_empty() {
                        let _ = crate::ui::fluent_dialog::show_message(
                            self.hwnd,
                            crate::ui::i18n::t("menu.tools.discover_smb"),
                            crate::ui::i18n::t("menu.tools.discover_smb_empty"),
                        );
                    } else {
                        let items: Vec<String> = hosts
                            .iter()
                            .map(|h| format!("{} ({})", h.name, h.address))
                            .collect();
                        let spec = crate::ui::fluent_dialog::FluentFormSpec::new(
                            crate::ui::i18n::t("smb.picker.title"),
                        )
                        .width_dip(480)
                        .field(crate::ui::fluent_dialog::FluentField::list(
                            "host",
                            crate::ui::i18n::t("smb.picker.subtitle"),
                            items,
                            Some(0),
                            180,
                        ))
                        .button(crate::ui::i18n::t("settings.btn.ok"), true);
                        let _ = crate::ui::fluent_dialog::show_fluent_form(
                            self.hwnd,
                            &spec,
                            self.is_dark(),
                            self.dpi,
                        );
                    }
                }
                LRESULT(0)
            }
            MSG_LAN_EVENT => {
                self.on_lan_events();
                LRESULT(0)
            }
            MSG_WAN_SESSION_READY => {
                self.on_wan_session_ready(lparam);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == SNAPSHOT_RETRY_TIMER_ID {
                    self.on_snapshot_retry_timer();
                    return LRESULT(0);
                }
                if wparam.0 == MOTION_TIMER_ID {
                    self.on_motion_timer();
                    return LRESULT(0);
                }
                if wparam.0 == STEPPER_REPEAT_TIMER_ID {
                    self.on_stepper_repeat_timer();
                    return LRESULT(0);
                }
                if wparam.0 == STARTUP_TIMER_ID {
                    self.on_startup_timer();
                    return LRESULT(0);
                }
                if wparam.0 == CONSOLE_POLL_TIMER_ID {
                    self.poll_pending_scan_completion();
                    if self.console_open
                        && crate::platform::console::log_generation() != self.console_log_gen
                    {
                        self.sync_console_drawer();
                        self.invalidate();
                    }
                    return LRESULT(0);
                }

                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            _ => {
                // SAFETY: forwards to the default window procedure.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }

    // ---- Lifecycle ---------------------------------------------------------------------------

    fn on_create(&mut self) -> bool {
        self.dpi = query_window_dpi(self.hwnd);
        // Extend DWM frame into client area to eliminate white line artifacts on custom titlebar
        let margins = windows::Win32::UI::Controls::MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        let _ = unsafe {
            windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(self.hwnd, &margins)
        };
        // The native menu bar is created before the first layout so the client height it consumes
        // is already part of every rectangle (contract 3.1).
        self.create_menu_bar();
        self.refresh_accessibility_settings();
        self.renderer.on_dpi_changed(self.dpi, self.hwnd);
        self.rebuild_edit_brush();

        // Native EDIT for the destination: IME, caret, selection and clipboard stay OS-provided
        // (contract 3.4). WS_TABSTOP is required for the keyboard model. Created hidden.
        let edit_class = to_wide("EDIT");
        let empty = to_wide("");
        let edit_id = HMENU(EDIT_CONTROL_ID as isize as *mut core::ffi::c_void);
        // SAFETY: the class/text strings outlive the call; the window owns the EDIT.
        let edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(edit_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                ws(&[
                    WS_CHILD.0,
                    WS_TABSTOP.0,
                    ES_AUTOHSCROLL as u32,
                    ES_LEFT as u32,
                ]),
                0,
                0,
                10,
                10,
                Some(&self.hwnd),
                Some(&edit_id),
                self.instance,
                None,
            )
        };
        let Ok(edit) = edit else {
            return false;
        };
        self.edit = edit;
        crate::ui::accessibility::label_control(edit, crate::ui::i18n::t("ui.dest"), crate::ui::i18n::t("ui.dest_hint"));
        self.edit_subclassed = unsafe {
            SetWindowSubclass(
                edit,
                Some(edit_subclass_proc),
                1,
                self as *mut MainWindow as usize,
            )
            .as_bool()
        };
        self.update_edit_font();
        self.update_cue_banner();
        // SAFETY: both windows are live; dropping files on either is accepted.
        unsafe {
            DragAcceptFiles(self.edit, true);
            DragAcceptFiles(self.hwnd, true);
        }
        self.create_tooltip();

        // Native EDIT for the search box: the same IME/caret/clipboard contract as the destination
        // field, so search is a real text input rather than a painted placeholder.
        let search_class = to_wide("EDIT");
        let search_id = HMENU(SEARCH_CONTROL_ID as isize as *mut core::ffi::c_void);
        // SAFETY: the class/text strings outlive the call; the window owns the EDIT.
        let search = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(search_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                ws(&[
                    WS_CHILD.0,
                    WS_TABSTOP.0,
                    ES_AUTOHSCROLL as u32,
                    ES_LEFT as u32,
                ]),
                0,
                0,
                10,
                10,
                Some(&self.hwnd),
                Some(&search_id),
                self.instance,
                None,
            )
        };
        if let Ok(search) = search {
            self.search_edit = search;
            crate::ui::accessibility::label_control(
                search,
                crate::ui::i18n::tf("fluent.search"),
                crate::ui::i18n::tf("fluent.search"),
            );
            // SAFETY: the EDIT is live; the same font as the destination field is applied.
            unsafe {
                let _ = SetWindowSubclass(
                    search,
                    Some(search_subclass_proc),
                    2,
                    self as *mut MainWindow as usize,
                );
                let _ = SendMessageW(
                    search,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
            self.update_search_cue_banner();
        }

        let path_id = HMENU(PATH_EDIT_CONTROL_ID as isize as *mut core::ffi::c_void);
        let path_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(search_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                ws(&[
                    WS_CHILD.0,
                    WS_TABSTOP.0,
                    ES_AUTOHSCROLL as u32,
                    ES_LEFT as u32,
                ]),
                0,
                0,
                10,
                10,
                Some(&self.hwnd),
                Some(&path_id),
                self.instance,
                None,
            )
        };
        if let Ok(hwnd_edit) = path_hwnd {
            self.path_edit = hwnd_edit;
            unsafe {
                let _ = SetWindowSubclass(
                    hwnd_edit,
                    Some(path_edit_subclass_proc),
                    3,
                    self as *mut MainWindow as usize,
                );
                let _ = SendMessageW(
                    hwnd_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
        }

        let filter_id = HMENU(FILTER_EDIT_CONTROL_ID as isize as *mut core::ffi::c_void);
        let filter_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(search_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                ws(&[
                    WS_CHILD.0,
                    WS_TABSTOP.0,
                    ES_AUTOHSCROLL as u32,
                    ES_LEFT as u32,
                ]),
                0,
                0,
                10,
                10,
                Some(&self.hwnd),
                Some(&filter_id),
                self.instance,
                None,
            )
        };
        if let Ok(hwnd_edit) = filter_hwnd {
            self.filter_edit = hwnd_edit;
            unsafe {
                let _ = SetWindowSubclass(
                    hwnd_edit,
                    Some(filter_edit_subclass_proc),
                    4,
                    self as *mut MainWindow as usize,
                );
                let _ = SendMessageW(
                    hwnd_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
            self.update_search_cue_banner();
        }
        self.create_workspace_edits();

        // Startup layer: only for an interactive launch, never for a scheduled/headless run.
        if !self.unattended {
            self.startup_preparing = true;
            self.startup_started = Instant::now();
            self.startup_frame_done = false;
            // SAFETY: the window is live; the timer is killed when the layer closes.
            unsafe {
                let _ = SetTimer(self.hwnd, STARTUP_TIMER_ID, 16, None);
            }
        }

        self.snapshot
            .post_target
            .store(self.hwnd.0 as usize, Ordering::Release);
        // SAFETY: RegisterWindowMessageW returns 0 on failure, which is handled by the caller.
        self.taskbar_created_message = unsafe {
            let name = to_wide("TaskbarCreated");
            RegisterWindowMessageW(PCWSTR::from_raw(name.as_ptr()))
        };
        self.install_engine_callbacks();

        // Phase 2: load persisted settings before the first frame, then create the tray icon.
        match Settings::load() {
            Ok(settings) => self.settings = settings,
            Err(error) => {
                self.settings = Settings::defaults();
                if !error.is_empty() {
                    self.result_text = format!("Settings: {error}");
                    // Move a corrupt settings.json aside so the next save cannot silently destroy
                    // the user's original file (PH2-10).
                    let settings_path = Settings::default_storage_path();
                    if !settings_path.is_empty()
                        && path_utils::file_exists(&settings_path)
                        && Settings::backup_corrupt_file(&settings_path)
                    {
                        self.result_text
                            .push_str(" (backed up as settings.json.bad)");
                    }
                }
            }
        }
        crate::ui::i18n::set_current_language(crate::ui::i18n::Language::from_code(&self.settings.language));
        self.update_cue_banner();
        self.update_search_cue_banner();
        self.create_menu_bar();
        self.apply_settings_to_ui();
        // Real volumes for the sidebar; refreshed again on a display/settings change.
        self.refresh_drive_cache();
        // Start in the configured default transfer mode ("Default mode at startup").
        if let Some(mode) = crate::core::types::TransferMode::ALL
            .iter()
            .copied()
            .find(|mode| mode.label() == self.settings.default_mode)
        {
            self.set_transfer_mode(mode);
        }
        if self.unattended {
            // Headless `/job=` run: no notification-area icon (nothing may pop up).
            self.tray_available = false;
        } else {
            self.tray_available = self.tray.add(self.hwnd, self.app_icon, "SuperCopy - Ready");
        }
        if !self.tray_available && !self.unattended {
            crate::platform::console::log_event("TRAY", "Tray icon unavailable");
        }

        self.compute_layout_internal();
        self.update_edit_chrome();
        self.update_menu_state();
        true
    }

    fn install_engine_callbacks(&mut self) {
        let Some(engine) = self.engine.as_mut() else {
            return;
        };
        let progress_shared = self.snapshot.clone();
        engine.set_progress_callback(Some(Arc::new(move |progress: &CopyProgress| {
            progress_shared.post_progress(progress.clone());
        })));
        let item_shared = self.snapshot.clone();
        engine.set_item_status_callback(Some(Arc::new(move |item: &JobItem| {
            item_shared.post_item(item.id, item.state, item.verified);
        })));
        let state_shared = self.snapshot.clone();
        engine.set_state_change_callback(Some(Arc::new(
            move |_from: EngineState, to: EngineState| {
                state_shared.post_state(to);
            },
        )));
        engine.set_conflict_callback(None);
    }

    fn ensure_engine(&mut self) {
        if self.engine.is_none() {
            self.engine = Some(CopyEngine::new());
            self.install_engine_callbacks();
        }
    }

    fn on_destroy(&mut self) {
        // Abort any pending worker-thread host-key prompt before the engine shutdown waits.
        crate::ui::host_key::clear_main_window();
        self.hide_tooltip();
        if !self.tooltip.is_invalid() {
            // SAFETY: the tooltip is owned by this window and destroyed once.
            unsafe {
                let _ = DestroyWindow(self.tooltip);
            }
            self.tooltip = HWND(std::ptr::null_mut());
            self.tooltip_tool_added = false;
        }
        if !self.settings_view.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.settings_view);
            }
            self.settings_view = HWND(std::ptr::null_mut());
        }
        self.tray.remove();
        self.tray_available = false;
        self.snapshot.post_target.store(0, Ordering::Release);
        self.snapshot.torn_down.store(true, Ordering::Release);
        // Updater worker: cancel cooperatively and wait at most 2 s; detach on timeout.
        if let Some(job) = self.update_job.as_ref() {
            job.post_target.store(0, Ordering::Release);
            job.cancel.cancel();
        }
        if let Some(thread) = self.update_thread.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && !thread.is_finished() {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                drop(thread);
                self.ui_exception = true;
            }
        }
        self.update_running.store(false, Ordering::Release);
        self.update_job = None;

        // Off-thread job build: cancel it and stop it posting to the dying window. A worker that
        // is still blocked in a remote listing is detached (the flag suppresses later posts).
        if let Some(mut worker) = self.scan_worker.take() {
            worker.set_torn_down();
            worker.join_if_finished();
        }
        self.scanning = false;
        self.pending_scan = None;

        // Cross-process run coordination: stop a pending wait and release the slot (the drop runs
        // on this UI thread, the one that acquired it).
        if let Some(cancel) = self.slot_wait_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.waiting_for_slot = false;
        self.release_run_slot();

        let already_timed_out = self.shutdown_timed_out;
        let joined = if already_timed_out {
            false
        } else {
            self.stop_engine_bounded()
        };
        if let Some(engine) = self.engine.as_mut() {
            engine.set_progress_callback(None);
            engine.set_item_status_callback(None);
            engine.set_conflict_callback(None);
            engine.set_state_change_callback(None);
        }
        if !self.hwnd.is_invalid() {
            // SAFETY: the window is live; both timers were created by this window.
            unsafe {
                let _ = KillTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID);
                let _ = KillTimer(self.hwnd, MOTION_TIMER_ID);
            }
        }
        if self.high_res_timer_active {
            unsafe {
                let _ = timeEndPeriod(1);
            }
            self.high_res_timer_active = false;
        }
        for st in &mut self.browser_panes {
            if let Some(cancel) = st.cancel.take() {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        if let Some(cancel) = self.wan_share_recv_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.motion_active = false;
        if !self.edit.is_invalid() && self.edit_subclassed {
            // SAFETY: the subclass is removed exactly once before the control is destroyed.
            unsafe {
                let _ = RemoveWindowSubclass(self.edit, Some(edit_subclass_proc), 1);
            }
            self.edit_subclassed = false;
        }
        if !self.search_edit.is_invalid() {
            // SAFETY: remove search_subclass_proc before destruction so no dangling `*mut MainWindow`
            // ref_data can ever be dereferenced during/after teardown.
            unsafe {
                let _ = RemoveWindowSubclass(self.search_edit, Some(search_subclass_proc), 2);
            }
            self.search_edit = HWND(std::ptr::null_mut());
        }
        if !self.path_edit.is_invalid() {
            // SAFETY: remove path_edit_subclass_proc before destruction.
            unsafe {
                let _ = RemoveWindowSubclass(self.path_edit, Some(path_edit_subclass_proc), 3);
            }
            self.path_edit = HWND(std::ptr::null_mut());
        }
        if !self.filter_edit.is_invalid() {
            // SAFETY: remove filter_edit_subclass_proc before destruction.
            unsafe {
                let _ = RemoveWindowSubclass(self.filter_edit, Some(filter_edit_subclass_proc), 4);
            }
            self.filter_edit = HWND(std::ptr::null_mut());
        }
        self.lan_ws.service = None;
        if !self.menu_bar.is_invalid() && !self.hwnd.is_invalid() {
            // SAFETY: the menu belongs to this window and is destroyed once.
            unsafe {
                let _ = SetMenu(self.hwnd, None);
                let _ = DestroyMenu(self.menu_bar);
            }
            self.menu_bar = HMENU::default();
        }
        if !self.app_menu.is_invalid() {
            // SAFETY: the popup app menu is owned by MainWindow and must be destroyed on teardown.
            unsafe {
                let _ = DestroyMenu(self.app_menu);
            }
            self.app_menu = HMENU::default();
        }

        if !self.hwnd.is_invalid() {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(self.hwnd, &mut rect) }.is_ok() {
                self.settings.window_x = rect.left;
                self.settings.window_y = rect.top;
                self.settings.window_w = (rect.right - rect.left).max(400);
                self.settings.window_h = (rect.bottom - rect.top).max(300);
                let path = Settings::default_storage_path();
                let _ = self.settings.save_to_file(&path);
            }
        }
        if self.settings.defender_bypass && crate::platform::security::is_process_elevated() {
            let _ = crate::platform::defender::remove_process_exclusion("SuperCopy.exe");
        }

        self.edit = HWND(std::ptr::null_mut());
        self.hwnd = HWND(std::ptr::null_mut());
        let failed = self.renderer.has_error()
            || self.ui_exception
            || self.shutdown_timed_out
            || already_timed_out
            || !joined;
        // SAFETY: posting the quit is always valid on the UI thread.
        unsafe {
            PostQuitMessage(if failed { 1 } else { 0 });
        }
    }



    fn on_unhandled_exception(&mut self) {
        self.ui_exception = true;
        if !self.hwnd.is_invalid() && !self.closing {
            // SAFETY: the window is live; close through the normal path.
            let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }

    // ---- Custom frame, startup layer, search and Fluent model -------------------------------

    /// The window is maximised (checked through the real window state, not a cached flag).
    fn is_maximized(&self) -> bool {
        // SAFETY: IsZoomed takes a live window handle.
        !self.hwnd.is_invalid() && unsafe { IsZoomed(self.hwnd) }.as_bool()
    }

    /// True while the shell is minimized; the owned settings window has to hide with it.
    fn is_minimized(&self) -> bool {
        // SAFETY: IsIconic takes a live window handle.
        !self.hwnd.is_invalid() && unsafe { IsIconic(self.hwnd) }.as_bool()
    }

    /// `WM_NCCALCSIZE`: the shell draws its own caption, so the client covers the whole window.
    ///
    /// A maximised window is clamped to the monitor work area by shrinking the proposed rectangle
    /// with the padded frame metrics; without that the client would overhang the screen edges.
    fn on_nc_calc_size(&self, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if wparam.0 == 0 {
            // SAFETY: lparam is the caller's RECT for the wParam == FALSE form.
            return unsafe { DefWindowProcW(self.hwnd, WM_NCCALCSIZE, wparam, lparam) };
        }
        if self.is_maximized() && lparam.0 != 0 {
            // SAFETY: WM_NCCALCSIZE passes a live NCCALCSIZE_PARAMS for the TRUE form.
            let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
            let dpi = if self.dpi == 0 {
                query_window_dpi(self.hwnd)
            } else {
                self.dpi
            };
            // Use GetSystemMetricsForDpi directly (it already returns DPI-scaled pixels;
            // multiplying by `dpi / 96.0` double-scaled the inset and left a border halo).
            let (pad_x, pad_y) = unsafe {
                use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
                let padded = GetSystemMetricsForDpi(
                    windows::Win32::UI::WindowsAndMessaging::SM_CXPADDEDBORDER,
                    dpi,
                );
                let cx = GetSystemMetricsForDpi(
                    windows::Win32::UI::WindowsAndMessaging::SM_CXSIZEFRAME,
                    dpi,
                ) + padded;
                let cy = GetSystemMetricsForDpi(
                    windows::Win32::UI::WindowsAndMessaging::SM_CYSIZEFRAME,
                    dpi,
                ) + padded;
                (cx, cy)
            };
            params.rgrc[0].left += pad_x;
            params.rgrc[0].top += pad_y;
            params.rgrc[0].right -= pad_x;
            params.rgrc[0].bottom -= pad_y;

            // Clamp precisely to the monitor work area when taskbar is non-autohide,
            // or leave a 1px bottom inset when auto-hide taskbar needs mouse activation.
            unsafe {
                use windows::Win32::Graphics::Gdi::{
                    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
                };
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    if mi.rcWork == mi.rcMonitor {
                        params.rgrc[0].bottom = (params.rgrc[0].bottom - 1).max(params.rgrc[0].top + 1);
                    }
                }
            }
        }
        LRESULT(0)
    }

    /// `WM_NCHITTEST`: resize bands at the edges, drag caption on the bar, client everywhere else.
    fn on_nc_hit_test(&self, lparam: LPARAM) -> LRESULT {
        let mut point = POINT {
            x: signed_x(lparam.0),
            y: signed_y(lparam.0),
        };
        // SAFETY: the window is live; the screen point is converted in place.
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut point);
        }
        let dip = self.renderer.pixel_to_dip(point);
        let width = theme::width(self.layout.client);
        let height = theme::height(self.layout.client);
        let border = K_RESIZE_BORDER_DIP;
        if !self.is_maximized() {
            let left = dip.x < border;
            let right = dip.x >= width - border;
            let top = dip.y < border;
            let bottom = dip.y >= height - border;
            let code = match (left, right, top, bottom) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => HTCLIENT,
            };
            if code != HTCLIENT {
                return LRESULT(code as isize);
            }
        }
        // A control under the cursor keeps its own hit test so clicks reach it.
        let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);
        if hit.hit != UiHit::None {
            return LRESULT(HTCLIENT as isize);
        }
        if theme::contains(self.layout.title_bar, dip.x, dip.y) {
            return LRESULT(HTCAPTION as isize);
        }
        LRESULT(HTCLIENT as isize)
    }

    /// Advances the startup layer's spinner and dismisses it when it has done its job.
    fn on_startup_timer(&mut self) {
        if !self.startup_preparing {
            return;
        }
        let elapsed = self.startup_started.elapsed();
        // A hidden window (start-to-tray, remote session) never paints, so `startup_frame_done`
        // would stay false and the timer would spin forever: cap the layer at three seconds.
        if elapsed >= Duration::from_millis(STARTUP_MIN_MILLIS)
            && (self.startup_frame_done || elapsed >= Duration::from_secs(3))
        {
            self.end_startup();
            return;
        }
        self.invalidate();
    }

    /// Closes the startup layer and restores the normal chrome.
    fn end_startup(&mut self) {
        if !self.startup_preparing {
            return;
        }
        self.startup_preparing = false;
        // SAFETY: the timer id belongs to this window.
        unsafe {
            let _ = KillTimer(self.hwnd, STARTUP_TIMER_ID);
        }
        self.update_edit_position();
        self.update_search_edit_position();
        if !self.settings.has_completed_welcome
            && !self.self_test_mode
            && !self.unattended
        {
            self.run_welcome_wizard();
        } else if !self.settings.onboarding_completed
            && !self.self_test_mode
            && !self.unattended
            && self.entries.is_empty()
        {
            self.open_onboarding_guide();
        }
        self.invalidate();
    }

    fn onboarding_target_rect(&self, step: usize) -> D2D_RECT_F {
        match step {
            0 => self.layout.new_transfer_btn,
            1 => self.layout.search_box,
            2 => self.layout.sidebar_nav_sites,
            3 => self.layout.sidebar_nav_lan,
            4 => self.layout.sidebar_settings,
            _ => self.layout.app_menu_button,
        }
    }

    fn sidebar_pill_target_y(&self) -> f32 {
        let rc = match self.fluent_sidebar_tab {
            TAB_HISTORY => self.layout.sidebar_nav_history,
            TAB_REMOTE_SITES => self.layout.sidebar_nav_sites,
            TAB_LAN_TRANSFER => self.layout.sidebar_nav_lan,
            TAB_SETTINGS => self.layout.sidebar_settings,
            _ => self.layout.sidebar_nav_transfers,
        };
        if theme::is_empty(rc) {
            -1.0
        } else {
            (rc.top + rc.bottom) * 0.5
        }
    }

    /// First-run Welcome Wizard: a single Fluent card modal choosing language (all 6 languages
    /// with instant retranslation), device display name, receive folder, and receive mode.
    fn run_welcome_wizard(&mut self) {
        use crate::ui::i18n::Language;

        let initial_lang = Language::from_code(&self.settings.language);
        let default_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "SuperCopy-PC".to_string());
        let current_name = if self.settings.device_display_name.trim().is_empty() {
            default_name
        } else {
            self.settings.device_display_name.trim().to_string()
        };
        let default_folder = crate::net_transfer::engine::default_lan_receive_dir();
        let current_folder = if self.settings.lan_receive_dir.trim().is_empty() {
            default_folder
        } else {
            std::path::PathBuf::from(self.settings.lan_receive_dir.trim())
        };

        let res = crate::ui::welcome_wizard::show_welcome_wizard(
            self.hwnd,
            initial_lang,
            &current_name,
            current_folder,
            &self.settings.lan_receive_confirm,
            self.is_dark(),
            self.dpi,
        );

        crate::ui::i18n::set_current_language(res.language);
        self.settings.language = res.language.code().to_string();
        if !res.device_name.trim().is_empty() {
            self.settings.device_display_name = res.device_name.trim().to_string();
            crate::net_transfer::engine::set_device_name(&self.settings.device_display_name);
        }
        self.settings.lan_receive_dir = res.receive_dir.to_string_lossy().into_owned();
        self.lan_ws.receive_dir = res.receive_dir.clone();
        if let Some(service) = &self.lan_ws.service {
            service.set_receive_dir(res.receive_dir);
        }
        self.settings.lan_receive_confirm = res.receive_confirm;

        self.settings.has_completed_welcome = true;
        self.settings.onboarding_completed = true;
        if !self.self_test_mode {
            let _ = self.settings.save();
        }
        if let Some(service) = &self.lan_ws.service {
            let mut cfg = service.config();
            cfg.receive_confirm = self.settings.lan_receive_confirm.clone();
            service.update_config(cfg);
        }
        self.update_cue_banner();
        self.create_menu_bar();
        self.update_tray_text();
        self.settings_view_lang = None;
        self.invalidate();
    }

    fn open_onboarding_guide(&mut self) {
        if self.self_test_mode {
            return;
        }
        self.hide_tooltip();
        self.search_open = false;
        self.composer_open = false;
        if self.fluent_sidebar_tab != TAB_TRANSFERS {
            self.navigate_to(TAB_TRANSFERS);
        }
        self.compute_layout_internal();
        self.onboarding_open = true;
        self.onboarding_step = 0;
        self.onboarding_spotlight = self.onboarding_target_rect(0);
        self.onboarding_pulse_phase = 0.0;
        // Hide native search EDIT while the spotlight overlay is open so it never punches through the dark scrim
        if !self.search_edit.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.search_edit, SW_HIDE);
            }
        }
        self.start_motion(600);
        self.invalidate();
    }

    fn close_onboarding_guide(&mut self) {
        if !self.onboarding_open {
            return;
        }
        self.onboarding_open = false;
        if !self.settings.onboarding_completed {
            self.settings.onboarding_completed = true;
            if !self.self_test_mode {
                let _ = self.settings.save();
            }
        }
        self.update_edit_position();
        self.update_search_edit_position();
        self.update_workspace_edits_position();
        self.invalidate();
    }

    fn advance_onboarding(&mut self, delta: i32) {
        if !self.onboarding_open {
            return;
        }
        let next = self.onboarding_step as i32 + delta;
        if next < 0 {
            self.onboarding_step = 0;
        } else if next >= 6 {
            self.close_onboarding_guide();
            return;
        } else {
            self.onboarding_step = next as usize;
            if self.reduced_motion {
                self.onboarding_spotlight = self.onboarding_target_rect(self.onboarding_step);
            } else {
                self.start_motion(320);
            }
        }
        self.invalidate();
    }

    /// Cue banner for the search box and browser filter box.
    fn update_search_cue_banner(&self) {
        if !self.search_edit.is_invalid() {
            let cue = to_wide(crate::ui::i18n::tf("fluent.search"));
            // SAFETY: the EDIT and cue string are live; EM_SETCUEBANNER copies the string.
            unsafe {
                let _ = SendMessageW(
                    self.search_edit,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(cue.as_ptr() as isize),
                );
            }
        }
        if !self.filter_edit.is_invalid() {
            let fcue = to_wide(crate::ui::i18n::tf("browser.filter.placeholder"));
            unsafe {
                let _ = SendMessageW(
                    self.filter_edit,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(fcue.as_ptr() as isize),
                );
            }
        }
    }

    fn center_edit_rect_dip(outer: D2D_RECT_F, left_inset: f32, right_inset: f32) -> D2D_RECT_F {
        let l = outer.left + left_inset;
        let r = (outer.right - right_inset).max(l + 10.0);
        let h = outer.bottom - outer.top;
        let edit_h = 20.0f32.min((h - 4.0).max(14.0));
        let top = outer.top + ((h - edit_h) * 0.5).max(0.0);
        theme::rect(l, top, r, top + edit_h)
    }

    /// Keeps the native search EDIT (and inline browser EDITs) on top of their drawn frames.
    fn update_search_edit_position(&mut self) {
        if !self.search_edit.is_invalid() {
            let visible = !self.startup_preparing
                && self.fluent_sidebar_tab != TAB_SETTINGS
                && !theme::is_empty(self.layout.search_box);
            if !visible {
                // SAFETY: the EDIT is live.
                unsafe {
                    let _ = ShowWindow(self.search_edit, SW_HIDE);
                }
            } else {
                // SAFETY: the EDIT is live.
                unsafe {
                    let _ = ShowWindow(self.search_edit, SW_SHOW);
                }
                // Leave room for the magnifier glyph drawn at the frame's leading edge.
                let inner = Self::center_edit_rect_dip(self.layout.search_box, 32.0, 10.0);
                let left = theme::px(inner.left, self.dpi);
                let top = theme::px(inner.top, self.dpi);
                let width = theme::px(theme::width(inner), self.dpi).max(10);
                let height = theme::px(theme::height(inner), self.dpi).max(10);
                // SAFETY: the EDIT is live; the position is in client pixels.
                unsafe {
                    let _ = SetWindowPos(
                        self.search_edit,
                        None,
                        left,
                        top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        self.update_browser_edits_position();
    }

    /// Keeps `path_edit` and `filter_edit` positioned over the active browser pane or hidden.
    fn update_browser_edits_position(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        let in_browser = !self.startup_preparing
            && !self.composer_open
            && self.fluent_sidebar_tab == TAB_BROWSER;

        if !self.path_edit.is_invalid() {
            let edit_pane = (0..if self.browser_dual_pane { 2 } else { 1 })
                .find(|&p| self.browser_panes[p].path_editing);
            let rect_opt = edit_pane.and_then(|p| {
                let r = self.layout.browser_panes[p].crumbs;
                (!theme::is_empty(r)).then_some(r)
            });
            if in_browser {
                if let Some(rc) = rect_opt {
                    let inner = Self::center_edit_rect_dip(rc, 6.0, 6.0);
                    unsafe {
                        let _ = ShowWindow(self.path_edit, SW_SHOW);
                        let _ = SetWindowPos(
                            self.path_edit,
                            Some(&windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
                            theme::px(inner.left, self.dpi),
                            theme::px(inner.top, self.dpi),
                            theme::px(theme::width(inner), self.dpi).max(10),
                            theme::px(theme::height(inner), self.dpi).max(10),
                            SWP_SHOWWINDOW,
                        );
                    }
                } else {
                    unsafe {
                        let _ = ShowWindow(self.path_edit, SW_HIDE);
                    }
                }
            } else {
                unsafe {
                    let _ = ShowWindow(self.path_edit, SW_HIDE);
                }
            }
        }

        if !self.filter_edit.is_invalid() {
            let active = self.active_browser_pane();
            let filter_pane = if self.browser_panes[active].filter_open {
                Some(active)
            } else if self.browser_dual_pane && self.browser_panes[1 - active].filter_open {
                Some(1 - active)
            } else {
                None
            };
            let rect_opt = filter_pane.and_then(|p| {
                let r = self.layout.browser_panes[p].filter_bar;
                (!theme::is_empty(r)).then_some(r)
            });
            if in_browser {
                if let Some(rc) = rect_opt {
                    let inner = Self::center_edit_rect_dip(rc, 24.0, 76.0);
                    unsafe {
                        let _ = ShowWindow(self.filter_edit, SW_SHOW);
                        let _ = SetWindowPos(
                            self.filter_edit,
                            None,
                            theme::px(inner.left, self.dpi),
                            theme::px(inner.top, self.dpi),
                            theme::px(theme::width(inner), self.dpi).max(10),
                            theme::px(theme::height(inner), self.dpi).max(10),
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                } else {
                    unsafe {
                        let _ = ShowWindow(self.filter_edit, SW_HIDE);
                    }
                }
            } else {
                unsafe {
                    let _ = ShowWindow(self.filter_edit, SW_HIDE);
                }
            }
        }
        self.update_workspace_edits_position();
    }

    /// Copies the native search text into the model so the drawing matches what was typed.
    fn sync_search_from_edit(&mut self) {
        if self.search_edit.is_invalid() {
            return;
        }
        let mut buffer = [0u16; 256];
        // SAFETY: the EDIT is live and the buffer is owned by this frame.
        let length = unsafe { GetWindowTextW(self.search_edit, &mut buffer) }.max(0) as usize;
        let text = String::from_utf16_lossy(&buffer[..length.min(buffer.len())]);
        if text != self.search_query {
            self.search_query = text;
            self.refresh_search_hits();
            self.invalidate();
        }
    }

    fn refresh_search_hits(&mut self) {
        let trimmed = self.search_query.trim();
        if trimmed.is_empty() || self.fluent_sidebar_tab == TAB_SETTINGS {
            self.search_open = false;
            self.search_hits.clear();
            self.search_selected = 0;
            return;
        }
        let mut files: Vec<crate::ui::search::SearchFileItem> = if self.fluent_sidebar_tab == TAB_BROWSER
            && !self.composer_open
        {
            let p = self.active_browser_pane();
            self.browser_panes[p]
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| crate::ui::search::SearchFileItem {
                    name: entry.name.clone(),
                    path: entry.path.clone(),
                    in_composer: false,
                    index,
                    browser_entry: Some((p, entry.is_dir)),
                })
                .collect()
        } else {
            let list = if self.running && self.composer_open {
                &self.composer_draft_entries
            } else {
                &self.entries
            };
            list.iter()
                .enumerate()
                .map(|(index, entry)| crate::ui::search::SearchFileItem {
                    name: leaf_name(&entry.path).to_string(),
                    path: entry.path.clone(),
                    in_composer: self.composer_open,
                    index,
                    browser_entry: None,
                })
                .collect()
        };
        if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
            // Also allow matching queued transfer items after browser entries.
            for (index, entry) in self.entries.iter().enumerate() {
                files.push(crate::ui::search::SearchFileItem {
                    name: leaf_name(&entry.path).to_string(),
                    path: entry.path.clone(),
                    in_composer: false,
                    index,
                    browser_entry: None,
                });
            }
        }
        let commands = crate::ui::search::default_commands();
        self.search_hits = crate::ui::search::search(trimmed, &files, &commands, 8);
        self.search_open = true;
        self.search_selected = if self.search_hits.is_empty() { -1 } else { 0 };
    }

    fn clear_search(&mut self) {
        if !self.search_edit.is_invalid() {
            let empty = to_wide("");
            unsafe {
                let _ = SetWindowTextW(self.search_edit, PCWSTR::from_raw(empty.as_ptr()));
            }
        }
        self.search_query.clear();
        self.search_hits.clear();
        self.search_open = false;
        self.search_selected = 0;
    }

    fn execute_search_hit(&mut self, index: usize) {
        let Some(hit) = self.search_hits.get(index).cloned() else {
            return;
        };
        self.clear_search();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }
        match hit.action {
            crate::ui::search::SearchAction::NavigateTab(tab) => {
                self.navigate_to(tab);
            }
            crate::ui::search::SearchAction::OpenSettingsPage { page, control_id } => {
                self.open_settings();
                SettingsDialog::reveal_setting(self.settings_view, page, control_id);
            }
            crate::ui::search::SearchAction::MenuCommand(cmd_id) => {
                self.on_menu_command(cmd_id);
            }
            crate::ui::search::SearchAction::SelectFile { in_composer, index } => {
                if index < self.entries.len() {
                    self.navigate_to(TAB_TRANSFERS);
                    if in_composer {
                        self.set_composer_open(true);
                    }
                    self.focused_row = index as i32;
                    self.ensure_focused_row_visible();
                    self.invalidate();
                }
            }
            crate::ui::search::SearchAction::SelectBrowserEntry { pane, index, is_dir } => {
                let p = pane.min(1);
                if let Some(entry) = self.browser_panes[p].entries.get(index).cloned() {
                    self.browser_active_pane = p;
                    if self.fluent_sidebar_tab != TAB_BROWSER {
                        self.navigate_to(TAB_BROWSER);
                    }
                    if is_dir {
                        self.browser_panes[p].path = entry.path;
                        self.start_browser_listing_for_pane(p);
                    } else {
                        let st = &mut self.browser_panes[p];
                        Arc::make_mut(&mut st.selected_set).clear();
                        Arc::make_mut(&mut st.selected_set).insert(index);
                        st.selected = index as i32;
                        st.anchor = Some(index);
                        let vis = ((theme::height(self.layout.browser_panes[p].bounds) - 96.0) / 30.0)
                            .floor()
                            .max(1.0) as usize;
                        if index < st.scroll || index >= st.scroll + vis {
                            st.scroll = index.saturating_sub(vis / 2);
                        }
                        self.invalidate();
                    }
                }
            }
        }
    }

    /// Leaf name of a path, for the Fluent rows (no allocation of a full path split).
    fn trigger_history_clear(&mut self, mode: u8) {
        if self.history_rows.is_empty() {
            return;
        }
        if !self.reduced_motion && !self.self_test_mode && !self.history_clear_anim_active {
            self.history_clear_mode = mode;
            self.history_clear_anim_active = true;
            self.history_clear_anim_t = 0.0;
            self.start_motion(1200);
            self.invalidate();
            return;
        }
        self.commit_history_clear(mode);
    }

    fn commit_history_clear(&mut self, mode: u8) {
        let done_lbl = crate::ui::i18n::tf("fluent.history.done");
        let is_done = |r: &crate::ui::renderer::FluentHistoryRow| -> bool {
            r.status == done_lbl
                || r.status.eq_ignore_ascii_case("Done")
                || r.status.eq_ignore_ascii_case("Completed")
                || r.verified
        };
        match mode {
            1 => {
                // Clear completed items
                self.history_rows.retain(|r| !is_done(r));
            }
            2 => {
                // Clear failed / canceled items
                self.history_rows.retain(|r| is_done(r));
            }
            255 => {
                // Visual-only broom sweep for single-item removal (row already removed).
            }
            _ => {
                self.history_rows.clear();
            }
        }
        self.selected_history_row = -1;
        save_history_rows(&self.history_rows);
        self.invalidate();
    }

    fn open_history_row_in_explorer(&self, idx: usize) {
        let Some(r) = self.history_rows.get(idx) else {
            return;
        };
        let raw_path = if !r.target_path.trim().is_empty() {
            r.target_path.trim().to_owned()
        } else {
            r.detail.split(" → ").next().unwrap_or(&r.detail).trim().to_owned()
        };
        if !crate::platform::shell::reveal_in_explorer(self.hwnd, &raw_path) {
            crate::platform::console::log_event(
                "UI",
                &format!("Show in Explorer skipped: no valid local path for '{}'", r.name),
            );
        }
    }

    fn record_history(&mut self, state: EngineState) {
        if state == EngineState::Completed && !self.reduced_motion && !self.self_test_mode {
            self.completion_flash_t = 1.0;
            self.start_motion(900);
        }
        let Some(first) = self.entries.first() else {
            return;
        };
        let detail = format!("{}  →  {}", first.path, self.destination);
        let status = match state {
            EngineState::Completed => crate::ui::i18n::tf("fluent.history.done"),
            EngineState::Failed => crate::ui::i18n::tf("fluent.history.failed"),
            _ => crate::ui::i18n::tf("fluent.history.cancelled"),
        };
        let verified = state == EngineState::Completed
            && !self.item_verified.is_empty()
            && self.item_verified.values().any(|&v| v);
        let leaf = leaf_name(&first.path);
        let target_path = if !self.destination.trim().is_empty() && !path_utils::is_remote_url(&self.destination) {
            std::path::Path::new(self.destination.trim())
                .join(&leaf)
                .to_string_lossy()
                .into_owned()
        } else if !path_utils::is_remote_url(&first.path) {
            first.path.clone()
        } else {
            String::new()
        };
        self.history_rows.insert(
            0,
            FluentHistoryRow {
                name: leaf,
                detail,
                size_text: format_bytes_for_ui(self.progress.total_bytes.max(self.progress.completed_bytes)),
                status: status.to_owned(),
                verified,
                target_path,
            },
        );
        self.history_rows.truncate(100);
        save_history_rows(&self.history_rows);
    }

    fn record_p2p_history(
        &mut self,
        is_wan: bool,
        incoming: bool,
        peer: &str,
        item_name: &str,
        size_text: String,
        success: bool,
        verified: bool,
    ) {
        let tag_key = match (is_wan, incoming) {
            (false, false) => "history.p2p.lan_send",
            (false, true) => "history.p2p.lan_recv",
            (true, false) => "history.p2p.wan_send",
            (true, true) => "history.p2p.wan_recv",
        };
        let tag = crate::ui::i18n::tf(tag_key);
        let peer_lbl = if peer.trim().is_empty() {
            crate::ui::i18n::t("lan.p2p.wan_peer")
        } else {
            peer.trim()
        };
        let detail = if incoming {
            format!("[{tag}] {peer_lbl}  →  {}", self.lan_ws.receive_dir.display())
        } else {
            format!("[{tag}] →  {peer_lbl}")
        };
        let name = if item_name.trim().is_empty() {
            tag.to_string()
        } else {
            item_name.trim().to_string()
        };
        let status = if success {
            crate::ui::i18n::tf("fluent.history.done")
        } else {
            crate::ui::i18n::tf("fluent.history.failed")
        };
        let target_path = if incoming {
            if !item_name.trim().is_empty() {
                self.lan_ws.receive_dir.join(item_name.trim()).to_string_lossy().into_owned()
            } else {
                self.lan_ws.receive_dir.to_string_lossy().into_owned()
            }
        } else {
            self.lan_ws
                .queued_paths
                .first()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        self.history_rows.insert(
            0,
            FluentHistoryRow {
                name,
                detail,
                size_text,
                status: status.to_owned(),
                verified: success && verified,
                target_path,
            },
        );
        self.history_rows.truncate(100);
        save_history_rows(&self.history_rows);
    }

    /// Real volumes for the sidebar, from the platform enumeration (cached at startup/refresh).
    fn fluent_devices(&self) -> Vec<FluentDevice> {
        self.drives_cache
            .iter()
            .filter(|drive| drive.ready)
            .take(3)
            .map(|drive| {
                let letter = format!("{}:", drive.letter);
                let selected = if self.fluent_sidebar_tab == TAB_BROWSER {
                    matches!(
                        &self.browser_panes[self.active_browser_pane()].source,
                        Some(crate::ui::mounts::BrowserSource::Local { letter: Some(ch), .. })
                        if ch.to_ascii_uppercase() == drive.letter.to_ascii_uppercase()
                    )
                } else {
                    self.destination
                        .to_ascii_uppercase()
                        .starts_with(&letter.to_ascii_uppercase())
                };
                let title = if drive.label.is_empty() {
                    letter
                } else {
                    format!("{} ({})", letter, drive.label)
                };
                let kind = match drive.kind {
                    "Cloud" => crate::ui::i18n::tf("fluent.device.cloud_disk"),
                    "Virtual" | "RAM disk" => crate::ui::i18n::tf("fluent.device.virtual_disk"),
                    "Network" => crate::ui::i18n::tf("fluent.device.network_disk"),
                    "Fixed" => crate::ui::i18n::tf("fluent.device.local_disk"),
                    _ => crate::ui::i18n::tf("fluent.device.external"),
                };
                let is_virtual_mount = matches!(drive.kind, "Cloud" | "Virtual" | "RAM disk");
                let free = self.drive_free.get(&drive.letter).copied();
                let total = drive.total_bytes;
                let has_capacity = !is_virtual_mount && total > 0 && free.is_some();
                let used = total.saturating_sub(free.unwrap_or(0));
                let used01 = if has_capacity {
                    (used as f64 / total as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                let capacity_text = if has_capacity {
                    format!("{} / {}", format_bytes_for_ui(used), format_bytes_for_ui(total))
                } else {
                    String::new()
                };
                let subtitle = if drive.kind == "Cloud" || drive.file_system.is_empty() {
                    kind.to_owned()
                } else {
                    format!("{} · {}", kind, drive.file_system)
                };
                let is_removable = drive.kind != "Fixed";
                FluentDevice {
                    title,
                    subtitle,
                    selected,
                    used01,
                    capacity_text,
                    has_capacity,
                    is_removable,
                }
            })
            .collect()
    }

    fn all_mounts(&self) -> Vec<(crate::core::remote::credentials::FtpSite, bool)> {
        let mut out: Vec<(crate::core::remote::credentials::FtpSite, bool)> = self
            .saved_mounts_cache
            .iter()
            .cloned()
            .map(|s| (s, false))
            .collect();
        for t in &self.transient_mounts {
            out.push((t.clone(), true));
        }
        out
    }

    fn fluent_mounts(&self) -> Vec<crate::ui::mounts::FluentMount> {
        let all = self.all_mounts();
        let active_key: Option<String> = if self.fluent_sidebar_tab == TAB_BROWSER {
            match &self.browser_panes[self.active_browser_pane()].source {
                Some(crate::ui::mounts::BrowserSource::Mount { site, .. }) => {
                    Some(crate::ui::mounts::mount_identity(site))
                }
                Some(crate::ui::mounts::BrowserSource::Local {
                    root,
                    letter: None,
                    ..
                }) => {
                    let trimmed = root.trim().trim_end_matches('\\');
                    all.iter()
                        .find(|(s, _)| {
                            s.protocol.eq_ignore_ascii_case("unc")
                                && s.remote_path
                                    .trim()
                                    .trim_end_matches('\\')
                                    .eq_ignore_ascii_case(trimmed)
                        })
                        .map(|(s, _)| crate::ui::mounts::mount_identity(s))
                }
                _ => None,
            }
        } else {
            None
        };
        crate::ui::mounts::build_fluent_mounts_with_status(
            &all,
            active_key.as_deref(),
            self.is_pro(),
            &self.mount_statuses,
        )
    }

    fn active_browser_pane(&self) -> usize {
        if self.browser_dual_pane {
            self.browser_active_pane.min(1)
        } else {
            0
        }
    }

    fn pane_title_subtitle(&self, pane: usize) -> (String, String, Option<String>) {
        let state = &self.browser_panes[pane.min(1)];
        match &state.source {
            Some(crate::ui::mounts::BrowserSource::Local {
                label,
                root,
                letter,
            }) => {
                let (title, subtitle) = if let Some(ch) = letter {
                    let letter_str = format!("{}:", ch.to_ascii_uppercase());
                    let drive_info = self
                        .drives_cache
                        .iter()
                        .find(|d| d.letter.to_ascii_uppercase() == ch.to_ascii_uppercase());
                    if let Some(drive) = drive_info {
                        let t = if drive.label.is_empty() {
                            letter_str
                        } else {
                            format!("{} ({})", letter_str, drive.label)
                        };
                        let kind = if drive.kind == "Fixed" {
                            crate::ui::i18n::tf("fluent.device.local_disk")
                        } else {
                            crate::ui::i18n::tf("fluent.device.external")
                        };
                        (t, format!("{} · {}", kind, drive.file_system))
                    } else {
                        let t = if label.is_empty() {
                            letter_str
                        } else {
                            label.clone()
                        };
                        (t, root.clone())
                    }
                } else {
                    let t = if label.is_empty() {
                        root.clone()
                    } else {
                        label.clone()
                    };
                    (t, "UNC".to_string())
                };
                (title, subtitle, None)
            }
            Some(crate::ui::mounts::BrowserSource::Mount { site, .. }) => {
                let title = if site.name.is_empty() {
                    site.host.clone()
                } else {
                    site.name.clone()
                };
                let subtitle = format!(
                    "{} · {}",
                    crate::ui::mounts::site_badge(&site.protocol),
                    crate::core::remote::browse::build_site_url(site, &state.path)
                );
                let disabled = crate::core::remote::browse::pro_required_reason(site, self.is_pro())
                    .map(|key| crate::ui::i18n::tf(key).to_string());
                (title, subtitle, disabled)
            }
            None => (String::new(), String::new(), None),
        }
    }

    fn build_browser_pane_model(&self, pane: usize) -> BrowserPaneModel {
        let p = pane.min(1);
        let state = &self.browser_panes[p];
        let (title, subtitle, disabled_reason) = self.pane_title_subtitle(p);
        let is_remote = matches!(
            state.source,
            Some(crate::ui::mounts::BrowserSource::Mount { .. })
        );
        let root_label = match &state.source {
            Some(crate::ui::mounts::BrowserSource::Local { .. }) => "",
            _ => title.as_str(),
        };
        let drive_label = match &state.source {
            Some(crate::ui::mounts::BrowserSource::Mount { site, .. }) => {
                let name = if site.name.trim().is_empty() {
                    site.host.as_str()
                } else {
                    site.name.as_str()
                };
                format!("{} ({})", name, crate::ui::mounts::site_badge(&site.protocol))
            }
            Some(crate::ui::mounts::BrowserSource::Local { .. }) | None => title.clone(),
        };
        let crumbs = if state.path.is_empty() {
            Vec::new()
        } else {
            crate::core::browser::breadcrumb_segments(root_label, &state.path, is_remote)
        };
        BrowserPaneModel {
            title,
            subtitle,
            drive_label,
            path: state.path.clone(),
            crumbs,
            entries: Arc::clone(&state.entries),
            total_entry_count: state.all_entries.len(),
            scroll: state.scroll,
            selected: state.selected,
            selected_set: Arc::clone(&state.selected_set),
            sort_col: state.sort_col,
            sort_asc: state.sort_asc,
            loading: state.loading,
            error: state.error.clone(),
            truncated: state.truncated,
            can_go_up: self.pane_can_go_up(p),
            disabled_reason,
            path_editing: state.path_editing,
            filter_open: state.filter_open,
            filter_query: state.filter_query.clone(),
            is_active: !self.browser_dual_pane || p == self.active_browser_pane(),
        }
    }



    fn selected_entries_in_pane(&self, pane: usize) -> Vec<crate::core::browser::BrowserEntry> {
        let state = &self.browser_panes[pane.min(1)];
        let mut out = Vec::new();
        if !state.selected_set.is_empty() {
            let mut indices: Vec<usize> = state.selected_set.iter().copied().collect();
            indices.sort_unstable();
            for idx in indices {
                if let Some(entry) = state.entries.get(idx) {
                    out.push(entry.clone());
                }
            }
        } else if state.selected >= 0 {
            if let Some(entry) = state.entries.get(state.selected as usize) {
                out.push(entry.clone());
            }
        }
        out
    }

    fn pane_transfer_url(&self, pane: usize, path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        match &self.browser_panes[pane.min(1)].source {
            Some(crate::ui::mounts::BrowserSource::Local { .. }) => Some(path.to_string()),
            Some(crate::ui::mounts::BrowserSource::Mount { site, .. }) => {
                if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some() {
                    return None;
                }
                let url = crate::core::remote::browse::build_transfer_url(site, path);
                (!url.is_empty()).then_some(url)
            }
            None => None,
        }
    }

    fn open_local_browser(&mut self, label: String, root: String, letter: Option<char>) {
        let pane = self.active_browser_pane();
        self.open_local_browser_in_pane(pane, label, root, letter);
    }

    fn open_local_browser_in_pane(
        &mut self,
        pane: usize,
        label: String,
        root: String,
        letter: Option<char>,
    ) {
        let p = pane.min(1);
        self.browser_active_pane = p;
        let st = &mut self.browser_panes[p];
        st.source = Some(crate::ui::mounts::BrowserSource::Local {
            label,
            root: root.clone(),
            letter,
        });
        st.path = root;
        st.scroll = 0;
        st.selected = -1;
        st.selected_set = Arc::new(HashSet::new());
        st.anchor = None;
        st.error.clear();
        st.path_editing = false;
        self.navigate_to(TAB_BROWSER);
        self.start_browser_listing_for_pane(p);
    }

    fn open_mount_browser(&mut self, index: usize) {
        let pane = self.active_browser_pane();
        self.open_mount_browser_in_pane(pane, index);
    }

    fn open_mount_browser_in_pane(&mut self, pane: usize, index: usize) {
        let Some((site, transient)) = self.all_mounts().get(index).cloned() else {
            return;
        };
        let p = pane.min(1);
        if crate::core::remote::browse::pro_required_reason(&site, self.is_pro()).is_some() {
            let init_path = crate::core::remote::browse::normalize_remote_path(&site.remote_path);
            self.browser_active_pane = p;
            let st = &mut self.browser_panes[p];
            st.source = Some(crate::ui::mounts::BrowserSource::Mount { site, transient });
            st.path = init_path;
            st.all_entries.clear();
            st.entries = Arc::new(Vec::new());
            st.selected_set = Arc::new(HashSet::new());
            st.anchor = None;
            st.loading = false;
            st.error.clear();
            st.truncated = false;
            st.scroll = 0;
            st.selected = -1;
            st.path_editing = false;
            self.navigate_to(TAB_BROWSER);
            return;
        }
        if site.protocol.eq_ignore_ascii_case("unc") {
            let root = site.remote_path.trim().to_string();
            let label = if site.name.trim().is_empty() {
                root.clone()
            } else {
                site.name.clone()
            };
            self.open_local_browser_in_pane(p, label, root, None);
            return;
        }
        let init_path = crate::core::remote::browse::normalize_remote_path(&site.remote_path);
        self.browser_active_pane = p;
        let st = &mut self.browser_panes[p];
        st.source = Some(crate::ui::mounts::BrowserSource::Mount { site, transient });
        st.path = init_path;
        st.scroll = 0;
        st.selected = -1;
        st.selected_set = Arc::new(HashSet::new());
        st.anchor = None;
        st.error.clear();
        st.path_editing = false;
        self.navigate_to(TAB_BROWSER);
        self.start_browser_listing_for_pane(p);
    }

    fn toggle_mount_connection(&mut self, index: usize) {
        let Some((site, _)) = self.all_mounts().get(index).cloned() else {
            return;
        };
        if crate::core::remote::browse::pro_required_reason(&site, self.is_pro()).is_some() {
            return;
        }
        let key = crate::ui::mounts::mount_identity(&site);
        let cur = self
            .mount_statuses
            .get(&key)
            .copied()
            .unwrap_or(crate::ui::mounts::MountStatus::Disconnected);
        if cur != crate::ui::mounts::MountStatus::Disconnected {
            self.mount_statuses
                .insert(key.clone(), crate::ui::mounts::MountStatus::Disconnected);
            let label = if site.name.trim().is_empty() {
                site.host.clone()
            } else {
                site.name.clone()
            };
            crate::platform::console::log_event("MOUNT", &format!("Disconnected mount: {}", label));
            for st in &mut self.browser_panes {
                let viewing_this = matches!(
                    &st.source,
                    Some(crate::ui::mounts::BrowserSource::Mount { site: active, .. })
                    if crate::ui::mounts::mount_identity(active) == key
                );
                if viewing_this {
                    if let Some(cancel) = st.cancel.take() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    st.generation = st.generation.wrapping_add(1);
                    st.loading = false;
                    st.all_entries.clear();
                    st.entries = Arc::new(Vec::new());
                    st.selected_set = Arc::new(HashSet::new());
                    st.anchor = None;
                    st.selected = -1;
                    st.truncated = false;
                    st.error.clear();
                }
            }
            self.invalidate();
        } else {
            self.open_mount_browser(index);
        }
    }

    fn open_add_mount_dialog(&mut self) {
        let Some((site, save_as_site)) =
            crate::ui::mount_dialog::show_mount_dialog(self.hwnd, self.is_dark(), self.dpi)
        else {
            return;
        };
        let target_id = crate::ui::mounts::mount_identity(&site);
        if save_as_site {
            self.saved_mounts_cache.push(site);
            let _ = crate::core::remote::credentials::save_sites(&self.saved_mounts_cache);
        } else {
            self.transient_mounts.push(site);
        }
        let all = self.all_mounts();
        let idx = all
            .iter()
            .position(|(s, _)| crate::ui::mounts::mount_identity(s) == target_id)
            .unwrap_or_else(|| all.len().saturating_sub(1));
        self.open_mount_browser(idx);
    }

    fn pane_can_go_up(&self, pane: usize) -> bool {
        let st = &self.browser_panes[pane.min(1)];
        match &st.source {
            Some(crate::ui::mounts::BrowserSource::Local { .. }) => {
                crate::core::browser::parent_dir(&st.path).is_some()
            }
            Some(crate::ui::mounts::BrowserSource::Mount { .. }) => {
                crate::core::remote::browse::parent_remote_path(&st.path).is_some()
            }
            None => false,
        }
    }

    fn toggle_browser_dual_pane(&mut self) {
        self.cancel_browser_path_edit();
        self.browser_drag = None;
        self.browser_dual_pane = !self.browser_dual_pane;
        if self.browser_dual_pane {
            if self.browser_panes[1].source.is_none() {
                let pane0_letter = match &self.browser_panes[0].source {
                    Some(crate::ui::mounts::BrowserSource::Local {
                        letter: Some(ch), ..
                    }) => Some(ch.to_ascii_uppercase()),
                    _ => None,
                };
                let target_drive = self
                    .drives_cache
                    .iter()
                    .find(|d| d.ready && Some(d.letter.to_ascii_uppercase()) != pane0_letter)
                    .or_else(|| self.drives_cache.iter().find(|d| d.ready));
                if let Some(drive) = target_drive {
                    let letter = drive.letter.to_ascii_uppercase();
                    let label = if drive.label.is_empty() {
                        format!("{}:", letter)
                    } else {
                        format!("{}: ({})", letter, drive.label)
                    };
                    let root = format!("{}:\\", letter);
                    self.browser_panes[1].source =
                        Some(crate::ui::mounts::BrowserSource::Local {
                            label,
                            root: root.clone(),
                            letter: Some(letter),
                        });
                    self.browser_panes[1].path = root;
                    self.start_browser_listing_for_pane(1);
                }
            }
        } else {
            self.browser_active_pane = 0;
            self.browser_panes[1].path_editing = false;
            self.browser_panes[1].filter_open = false;
            self.browser_panes[1].filter_query.clear();
        }
        self.compute_layout_internal();
        self.update_browser_edits_position();
        self.invalidate();
    }

    fn start_browser_listing_for_pane(&mut self, pane: usize) {
        let p = pane.min(1);
        let source_opt = self.browser_panes[p].source.clone();
        let Some(source) = source_opt else {
            return;
        };
        if let Some(cancel) = self.browser_panes[p].cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.browser_panes[p].generation = self.browser_panes[p].generation.wrapping_add(1);
        let generation = self.browser_panes[p].generation;
        if let crate::ui::mounts::BrowserSource::Mount { site, .. } = &source {
            if !site.protocol.eq_ignore_ascii_case("unc") {
                let clean = crate::core::remote::browse::normalize_remote_path_for_host(
                    &self.browser_panes[p].path,
                    &site.host,
                );
                self.browser_panes[p].path = clean;
            }
        }
        let path = self.browser_panes[p].path.clone();
        let mount_key = match &source {
            crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some() {
                    let st = &mut self.browser_panes[p];
                    st.loading = false;
                    st.all_entries.clear();
                    st.entries = Arc::new(Vec::new());
                    st.selected_set = Arc::new(HashSet::new());
                    st.anchor = None;
                    st.truncated = false;
                    self.invalidate();
                    return;
                }
                Some(crate::ui::mounts::mount_identity(site))
            }
            _ => None,
        };
        if let Some(ref key) = mount_key {
            self.mount_statuses
                .insert(key.clone(), crate::ui::mounts::MountStatus::Connecting);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let st = &mut self.browser_panes[p];
            st.cancel = Some(cancel.clone());
            st.loading = true;
            st.error.clear();
            st.all_entries.clear();
            st.entries = Arc::new(Vec::new());
            st.selected_set = Arc::new(HashSet::new());
            st.anchor = None;
            st.truncated = false;
            st.scroll = 0;
            st.selected = -1;
        }
        self.invalidate();

        if self.hwnd.is_invalid() {
            let (resolved_path, result) = match &source {
                crate::ui::mounts::BrowserSource::Local { .. } => {
                    let res = crate::core::browser::list_local_dir(
                        &path,
                        crate::core::browser::DEFAULT_BROWSER_LIMIT,
                    );
                    (path, res)
                }
                crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                    match crate::core::remote::browse::list_remote_with_resolved_path(
                        site,
                        &path,
                        crate::core::browser::DEFAULT_BROWSER_LIMIT,
                        None,
                    ) {
                        Ok((resolved, entries, truncated)) => (resolved, Ok((entries, truncated))),
                        Err(err) => (path, Err(err)),
                    }
                }
            };
            self.on_browser_result(BrowserResultPayload {
                pane: p,
                generation,
                path: resolved_path,
                mount_key,
                result,
            });
            return;
        }

        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let (resolved_path, result) = match &source {
                crate::ui::mounts::BrowserSource::Local { .. } => {
                    let res = crate::core::browser::list_local_dir(
                        &path,
                        crate::core::browser::DEFAULT_BROWSER_LIMIT,
                    );
                    (path, res)
                }
                crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                    match crate::core::remote::browse::list_remote_with_resolved_path(
                        site,
                        &path,
                        crate::core::browser::DEFAULT_BROWSER_LIMIT,
                        None,
                    ) {
                        Ok((resolved, entries, truncated)) => (resolved, Ok((entries, truncated))),
                        Err(err) => (path, Err(err)),
                    }
                }
            };
            if cancel.load(std::sync::atomic::Ordering::Relaxed) || hwnd_raw == 0 {
                return;
            }
            let payload = Box::new(BrowserResultPayload {
                pane: p,
                generation,
                path: resolved_path,
                mount_key,
                result,
            });
            let raw_ptr = Box::into_raw(payload);
            // SAFETY: hwnd_raw is the main window handle while it lives; if PostMessageW fails,
            // we reclaim and drop raw_ptr immediately so nothing leaks.
            let posted = unsafe {
                PostMessageW(
                    HWND(hwnd_raw as *mut core::ffi::c_void),
                    MSG_BROWSER_RESULT,
                    WPARAM(0),
                    LPARAM(raw_ptr as isize),
                )
            };
            if posted.is_err() {
                // SAFETY: PostMessageW rejected raw_ptr, so ownership remained here.
                unsafe {
                    drop(Box::from_raw(raw_ptr));
                }
            }
        });
    }

    fn apply_pane_filter_and_sort(&mut self, pane: usize) {
        let show_hidden = self.show_hidden_files;
        let st = &mut self.browser_panes[pane.min(1)];
        let needle = if st.filter_open {
            st.filter_query.trim().to_lowercase()
        } else {
            String::new()
        };
        let mut list: Vec<crate::core::browser::BrowserEntry> = st
            .all_entries
            .iter()
            .filter(|e| (show_hidden || !e.is_hidden) && (needle.is_empty() || e.name.to_lowercase().contains(&needle)))
            .cloned()
            .collect();
        let sort_col = st.sort_col;
        let sort_asc = st.sort_asc;
        list.sort_by(|a, b| {
            let dir_ord = b.is_dir.cmp(&a.is_dir);
            if dir_ord != std::cmp::Ordering::Equal {
                return dir_ord;
            }
            let col_ord = match sort_col {
                1 => a
                    .size
                    .cmp(&b.size)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                2 => a
                    .modified_ts
                    .cmp(&b.modified_ts)
                    .then_with(|| a.modified.cmp(&b.modified))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                _ => a
                    .name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name)),
            };
            if sort_asc {
                col_ord
            } else {
                col_ord.reverse()
            }
        });
        st.entries = Arc::new(list);
        st.selected_set = Arc::new(HashSet::new());
        st.anchor = None;
        st.scroll = 0;
        st.selected = if st.entries.is_empty() { -1 } else { 0 };
    }

    fn toggle_show_hidden_files(&mut self) {
        self.show_hidden_files = !self.show_hidden_files;
        self.apply_pane_filter_and_sort(0);
        if self.browser_dual_pane || !self.browser_panes[1].all_entries.is_empty() {
            self.apply_pane_filter_and_sort(1);
        }
        self.invalidate();
    }

    fn toggle_browser_sort_for_pane(&mut self, pane: usize, col: u8) {
        let p = pane.min(1);
        self.browser_active_pane = p;
        let st = &mut self.browser_panes[p];
        if st.sort_col == col {
            st.sort_asc = !st.sort_asc;
        } else {
            st.sort_col = col;
            st.sort_asc = true;
        }
        self.apply_pane_filter_and_sort(p);
        self.invalidate();
    }

    fn on_browser_result(&mut self, payload: BrowserResultPayload) {
        if let Some(ref key) = payload.mount_key {
            let status = match &payload.result {
                Ok(_) => crate::ui::mounts::MountStatus::Connected,
                Err(_) => crate::ui::mounts::MountStatus::Disconnected,
            };
            self.mount_statuses.insert(key.clone(), status);
        }
        let p = payload.pane.min(1);
        if payload.generation != self.browser_panes[p].generation {
            self.invalidate();
            return;
        }
        {
            let st = &mut self.browser_panes[p];
            st.loading = false;
            st.cancel = None;
            st.path = payload.path;
        }
        match payload.result {
            Ok((entries, truncated)) => {
                let st = &mut self.browser_panes[p];
                st.all_entries = entries;
                st.truncated = truncated;
                st.error.clear();
                self.apply_pane_filter_and_sort(p);
            }
            Err(err) => {
                let st = &mut self.browser_panes[p];
                crate::platform::console::log_event(
                    "MOUNT",
                    &format!("Directory listing failed ({}): {}", st.path, err),
                );
                st.all_entries.clear();
                st.entries = Arc::new(Vec::new());
                st.selected_set = Arc::new(HashSet::new());
                st.anchor = None;
                st.truncated = false;
                st.error = err;
                st.scroll = 0;
                st.selected = -1;
            }
        }
        self.compute_layout_internal();
        self.update_browser_edits_position();
        self.invalidate();
    }

    fn browser_go_up_for_pane(&mut self, pane: usize) {
        let p = pane.min(1);
        self.browser_active_pane = p;
        let st = &self.browser_panes[p];
        let parent = match &st.source {
            Some(crate::ui::mounts::BrowserSource::Local { .. }) => {
                crate::core::browser::parent_dir(&st.path)
            }
            Some(crate::ui::mounts::BrowserSource::Mount { .. }) => {
                crate::core::remote::browse::parent_remote_path(&st.path)
            }
            None => None,
        };
        if let Some(parent_path) = parent {
            self.browser_panes[p].path = parent_path;
            self.start_browser_listing_for_pane(p);
        }
    }

    fn browser_refresh_pane(&mut self, pane: usize) {
        let p = pane.min(1);
        if self.browser_panes[p].source.is_some() && !self.browser_panes[p].loading {
            self.start_browser_listing_for_pane(p);
        }
    }

    fn browser_activate_row_in_pane(&mut self, pane: usize, index: usize) {
        let p = pane.min(1);
        self.browser_active_pane = p;
        let Some(entry) = self.browser_panes[p].entries.get(index).cloned() else {
            return;
        };
        if entry.is_dir {
            self.browser_panes[p].path = entry.path;
            self.start_browser_listing_for_pane(p);
        } else {
            self.browser_panes[p].selected = index as i32;
            self.browser_add_to_transfer_from_pane(p);
        }
    }

    fn browser_add_to_transfer_from_pane(&mut self, pane: usize) {
        let p = pane.min(1);
        let entries = self.selected_entries_in_pane(p);
        let mut resolved: Vec<String> = entries
            .iter()
            .filter_map(|e| self.pane_transfer_url(p, &e.path))
            .collect();
        if resolved.is_empty() {
            let fallback = self.browser_panes[p].path.clone();
            if let Some(u) = self.pane_transfer_url(p, &fallback) {
                resolved.push(u);
            }
        }
        if !resolved.is_empty() {
            self.add_paths(&resolved);
            self.navigate_to(TAB_TRANSFERS);
            self.set_composer_open(true);
        }
    }

    fn browser_set_as_destination_from_pane(&mut self, pane: usize) {
        let p = pane.min(1);
        let st = &self.browser_panes[p];
        // Only override the current directory shown in the top path bar when the user explicitly
        // checked a single subfolder; otherwise always sync destination with the current folder.
        let checked_dir = if st.selected_set.len() == 1 {
            st.selected_set
                .iter()
                .next()
                .and_then(|&idx| st.entries.get(idx))
                .filter(|entry| entry.is_dir)
                .map(|entry| entry.path.clone())
        } else {
            None
        };
        let target_dir = checked_dir.unwrap_or_else(|| st.path.clone());
        if let Some(dest) = self.pane_transfer_url(p, &target_dir) {
            self.set_destination(&dest);
            // Automatically open the New Transfer (Composer) page with destination pre-filled.
            self.navigate_to(TAB_TRANSFERS);
            self.set_composer_open(true);
            self.invalidate();
        }
    }

    fn begin_browser_path_edit(&mut self, pane: usize) {
        let p = pane.min(1);
        if self.browser_panes[p].source.is_none() || self.fluent_sidebar_tab != TAB_BROWSER || self.composer_open {
            return;
        }
        self.browser_active_pane = p;
        for (idx, st) in self.browser_panes.iter_mut().enumerate() {
            st.path_editing = idx == p;
        }
        let path_text = self.browser_panes[p].path.clone();
        self.compute_layout_internal();
        self.update_browser_edits_position();
        if !self.path_edit.is_invalid() {
            let wide = to_wide(&path_text);
            unsafe {
                let _ = SetWindowTextW(self.path_edit, PCWSTR::from_raw(wide.as_ptr()));
                let _ = SetFocus(self.path_edit);
                let _ = SendMessageW(self.path_edit, EM_SETSEL_MSG, WPARAM(0), LPARAM(-1));
            }
        }
        self.invalidate();
    }

    fn commit_browser_path_edit(&mut self) {
        let Some(p) = (0..2).find(|&i| self.browser_panes[i].path_editing) else {
            return;
        };
        let mut text = String::new();
        if !self.path_edit.is_invalid() {
            let mut buf = [0u16; 1024];
            let len = unsafe { GetWindowTextW(self.path_edit, &mut buf) }.max(0) as usize;
            text = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        }
        let trimmed = text.trim();
        self.browser_panes[p].path_editing = false;
        self.update_browser_edits_position();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }
        if !trimmed.is_empty() {
            let normalized = match &self.browser_panes[p].source {
                Some(crate::ui::mounts::BrowserSource::Mount { .. }) => {
                    crate::core::remote::browse::normalize_remote_path(trimmed)
                }
                _ => path_utils::normalize_path(trimmed, false),
            };
            if !normalized.is_empty() && normalized != self.browser_panes[p].path {
                self.browser_panes[p].path = normalized;
                self.start_browser_listing_for_pane(p);
                return;
            }
        }
        self.invalidate();
    }

    fn cancel_browser_path_edit(&mut self) {
        let had = self.browser_panes.iter().any(|s| s.path_editing);
        if !had {
            return;
        }
        for st in &mut self.browser_panes {
            st.path_editing = false;
        }
        self.update_browser_edits_position();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }
        self.invalidate();
    }

    fn open_browser_filter(&mut self, pane: usize) {
        let p = pane.min(1);
        if self.fluent_sidebar_tab != TAB_BROWSER || self.composer_open {
            return;
        }
        self.browser_active_pane = p;
        for (idx, st) in self.browser_panes.iter_mut().enumerate() {
            if idx != p {
                st.filter_open = false;
            }
        }
        self.browser_panes[p].filter_open = true;
        let cur = self.browser_panes[p].filter_query.clone();
        self.compute_layout_internal();
        self.update_browser_edits_position();
        if !self.filter_edit.is_invalid() {
            let wide = to_wide(&cur);
            unsafe {
                let _ = SetWindowTextW(self.filter_edit, PCWSTR::from_raw(wide.as_ptr()));
                let _ = SetFocus(self.filter_edit);
                let _ = SendMessageW(self.filter_edit, EM_SETSEL_MSG, WPARAM(0), LPARAM(-1));
            }
        }
        self.invalidate();
    }

    fn close_browser_filter(&mut self, pane: usize) {
        let p = pane.min(1);
        let was_open = self.browser_panes[p].filter_open || !self.browser_panes[p].filter_query.is_empty();
        self.browser_panes[p].filter_open = false;
        self.browser_panes[p].filter_query.clear();
        if !self.filter_edit.is_invalid() {
            let empty = to_wide("");
            unsafe {
                let _ = SetWindowTextW(self.filter_edit, PCWSTR::from_raw(empty.as_ptr()));
            }
        }
        if was_open {
            self.apply_pane_filter_and_sort(p);
            self.compute_layout_internal();
            self.update_browser_edits_position();
            if !self.hwnd.is_invalid() {
                unsafe {
                    let _ = SetFocus(self.hwnd);
                }
            }
            self.invalidate();
        }
    }

    fn sync_browser_filter_from_edit(&mut self) {
        if self.filter_edit.is_invalid() {
            return;
        }
        let active = self.active_browser_pane();
        let pane = if self.browser_panes[active].filter_open {
            active
        } else if self.browser_dual_pane && self.browser_panes[1 - active].filter_open {
            1 - active
        } else {
            return;
        };
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(self.filter_edit, &mut buf) }.max(0) as usize;
        let query = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        if query != self.browser_panes[pane].filter_query {
            self.browser_panes[pane].filter_query = query;
            self.apply_pane_filter_and_sort(pane);
            self.invalidate();
        }
    }

    fn browser_copy_selected_paths(&self) {
        let p = self.active_browser_pane();
        let selected = self.selected_entries_in_pane(p);
        let paths: Vec<String> = if !selected.is_empty() {
            selected.into_iter().map(|e| e.path).collect()
        } else if !self.browser_panes[p].path.is_empty() {
            vec![self.browser_panes[p].path.clone()]
        } else {
            Vec::new()
        };
        if !paths.is_empty() {
            copy_text_to_clipboard(self.hwnd, &paths.join("\r\n"));
        }
    }

    fn browser_transfer_between_panes(&mut self, src_pane: usize, dst_pane: usize, is_move: bool) {
        if self.running || src_pane == dst_pane {
            return;
        }
        let sp = src_pane.min(1);
        let dp = dst_pane.min(1);
        let selected = self.selected_entries_in_pane(sp);
        if selected.is_empty() {
            return;
        }
        let sources: Vec<String> = selected
            .iter()
            .filter_map(|e| self.pane_transfer_url(sp, &e.path))
            .collect();
        let dst_path = self.browser_panes[dp].path.clone();
        let Some(dest_url) = self.pane_transfer_url(dp, &dst_path) else {
            return;
        };
        if sources.is_empty() || dest_url.is_empty() {
            return;
        }
        let kind = if is_move { JobKind::Move } else { JobKind::Copy };
        if self.running {
            let mode = if is_move { TransferMode::MoveOverwrite } else { self.transfer_mode };
            self.enqueue_transfer_batch(sources, dest_url, kind, mode);
            return;
        }
        self.clear_entries();
        self.add_paths(&sources);
        self.set_destination(&dest_url);
        self.set_transfer_kind(kind);
        self.start_operation(kind);
    }

    fn browser_dual_transfer(&mut self, is_move: bool) {
        if !self.browser_dual_pane {
            return;
        }
        let sp = self.active_browser_pane();
        let dp = 1 - sp;
        let selected = self.selected_entries_in_pane(sp);
        let mut sources: Vec<String> = selected
            .iter()
            .filter_map(|e| self.pane_transfer_url(sp, &e.path))
            .collect();
        if sources.is_empty() {
            let p_path = self.browser_panes[sp].path.clone();
            if let Some(u) = self.pane_transfer_url(sp, &p_path) {
                sources.push(u);
            }
        }
        let dst_path = self.browser_panes[dp].path.clone();
        let Some(dest_url) = self.pane_transfer_url(dp, &dst_path) else {
            return;
        };
        if sources.is_empty() || dest_url.is_empty() {
            return;
        }
        let kind = if is_move { JobKind::Move } else { JobKind::Copy };
        if self.running {
            let mode = if is_move { TransferMode::MoveOverwrite } else { self.transfer_mode };
            self.enqueue_transfer_batch(sources, dest_url, kind, mode);
            return;
        }
        self.clear_entries();
        self.add_paths(&sources);
        self.set_destination(&dest_url);
        self.set_transfer_kind(kind);
        self.start_operation(kind);
    }

    fn open_pane_drive_picker(&mut self, pane: usize) {
        if self.self_test_mode || self.hwnd.is_invalid() {
            return;
        }
        let p = pane.min(1);
        self.browser_active_pane = p;
        let ready_drives: Vec<crate::platform::drives::DriveEntry> = self
            .drives_cache
            .iter()
            .filter(|d| d.ready)
            .cloned()
            .collect();
        let mounts = self.all_mounts();
        if ready_drives.is_empty() && mounts.is_empty() {
            return;
        }
        let rc = self.layout.browser_panes[p].drive_picker;
        let mut screen = POINT {
            x: theme::px(rc.left, self.dpi),
            y: theme::px(rc.bottom, self.dpi),
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut screen);
        }
        let mut menu = crate::ui::fluent_menu::FluentMenu::new();
        for (idx, d) in ready_drives.iter().enumerate() {
            let letter = d.letter.to_ascii_uppercase();
            let lbl = if d.label.is_empty() {
                format!("{}:\\", letter)
            } else {
                format!("{}: ({})", letter, d.label)
            };
            menu = menu
                .item((idx + 1) as u32, lbl)
                .icon(crate::ui::fluent_menu::MenuIcon::Drive);
        }
        if !ready_drives.is_empty() && !mounts.is_empty() {
            menu = menu.separator();
        }
        for (idx, (site, _)) in mounts.iter().enumerate() {
            let name = if site.name.trim().is_empty() {
                site.host.as_str()
            } else {
                site.name.as_str()
            };
            let lbl = format!("{} ({})", name, crate::ui::mounts::site_badge(&site.protocol));
            let disabled =
                crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some();
            menu = menu
                .item((1000 + idx) as u32, lbl)
                .icon(crate::ui::fluent_menu::MenuIcon::Globe)
                .enabled(!disabled);
        }
        if let Some(cmd) = menu.show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion) {
            let id = cmd as usize;
            if id >= 1 && id <= ready_drives.len() {
                let d = &ready_drives[id - 1];
                let letter = d.letter.to_ascii_uppercase();
                let label = if d.label.is_empty() {
                    format!("{}:", letter)
                } else {
                    format!("{}: ({})", letter, d.label)
                };
                self.open_local_browser_in_pane(p, label, format!("{}:\\", letter), Some(letter));
            } else if id >= 1000 && id < 1000 + mounts.len() {
                self.open_mount_browser_in_pane(p, id - 1000);
            }
        }
    }

    fn browser_new_folder(&mut self) {
        let p = self.active_browser_pane();
        let Some(source) = self.browser_panes[p].source.clone() else {
            return;
        };
        let parent_path = self.browser_panes[p].path.clone();
        if parent_path.is_empty() {
            return;
        }
        if let crate::ui::mounts::BrowserSource::Mount { ref site, .. } = source {
            if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some() {
                return;
            }
        }
        let Some(name) = dialogs::prompt_input(
            self.hwnd,
            crate::ui::i18n::tf("browser.op.new_folder.title"),
            crate::ui::i18n::tf("browser.op.new_folder.prompt"),
            "",
        ) else {
            return;
        };
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let use_prompter = !self.unattended && !self.self_test_mode;
        std::thread::spawn(move || {
            let res = match &source {
                crate::ui::mounts::BrowserSource::Local { .. } => {
                    crate::core::browser::create_local_dir(&parent_path, &trimmed)
                }
                crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                    let prompter = use_prompter.then(|| {
                        Box::new(crate::ui::host_key::WindowHostKeyPrompter::new())
                            as Box<dyn crate::core::remote::ssh::HostKeyPrompter>
                    });
                    crate::core::remote::browse::create_remote_dir(
                        site,
                        &parent_path,
                        &trimmed,
                        prompter,
                    )
                }
            };
            Self::post_browser_op_done(hwnd_raw, p, "mkdir", res);
        });
    }

    fn browser_rename_selected(&mut self) {
        let p = self.active_browser_pane();
        let Some(source) = self.browser_panes[p].source.clone() else {
            return;
        };
        let Some(entry) = self.selected_entries_in_pane(p).into_iter().next() else {
            return;
        };
        if let crate::ui::mounts::BrowserSource::Mount { ref site, .. } = source {
            if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some() {
                return;
            }
        }
        let Some(new_name) = dialogs::prompt_input(
            self.hwnd,
            crate::ui::i18n::tf("browser.op.rename.title"),
            crate::ui::i18n::tf("browser.op.rename.prompt"),
            &entry.name,
        ) else {
            return;
        };
        let trimmed = new_name.trim().to_string();
        if trimmed.is_empty() || trimmed == entry.name {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let use_prompter = !self.unattended && !self.self_test_mode;
        std::thread::spawn(move || {
            let res = match &source {
                crate::ui::mounts::BrowserSource::Local { .. } => {
                    crate::core::browser::rename_local_entry(&entry.path, &trimmed)
                }
                crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                    let prompter = use_prompter.then(|| {
                        Box::new(crate::ui::host_key::WindowHostKeyPrompter::new())
                            as Box<dyn crate::core::remote::ssh::HostKeyPrompter>
                    });
                    crate::core::remote::browse::rename_remote_entry(
                        site,
                        &entry.path,
                        &trimmed,
                        prompter,
                    )
                }
            };
            Self::post_browser_op_done(hwnd_raw, p, "rename", res);
        });
    }

    fn browser_delete_selected(&mut self) {
        let p = self.active_browser_pane();
        let Some(source) = self.browser_panes[p].source.clone() else {
            return;
        };
        let targets = self.selected_entries_in_pane(p);
        if targets.is_empty() {
            return;
        }
        if let crate::ui::mounts::BrowserSource::Mount { ref site, .. } = source {
            if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some() {
                return;
            }
        }
        let msg = if targets.len() == 1 {
            crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("browser.op.delete.single"),
                &[&targets[0].name],
            )
        } else {
            crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("browser.op.delete.multi"),
                &[&targets.len().to_string()],
            )
        };
        if !self.self_test_mode
            && !self.unattended
            && !dialogs::confirm(
                self.hwnd,
                crate::ui::i18n::tf("browser.op.delete.title"),
                &msg,
            )
        {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let use_prompter = !self.unattended && !self.self_test_mode;
        std::thread::spawn(move || {
            let mut result: Result<String, String> = Ok(format!("deleted {} item(s)", targets.len()));
            for entry in &targets {
                let step = match &source {
                    crate::ui::mounts::BrowserSource::Local { .. } => {
                        crate::core::browser::delete_local_entry(&entry.path, entry.is_dir)
                    }
                    crate::ui::mounts::BrowserSource::Mount { site, .. } => {
                        let prompter = use_prompter.then(|| {
                            Box::new(crate::ui::host_key::WindowHostKeyPrompter::new())
                                as Box<dyn crate::core::remote::ssh::HostKeyPrompter>
                        });
                        crate::core::remote::browse::delete_remote_entry(
                            site,
                            &entry.path,
                            entry.is_dir,
                            prompter,
                        )
                    }
                };
                if let Err(err) = step {
                    result = Err(err);
                    break;
                }
            }
            Self::post_browser_op_done(hwnd_raw, p, "delete", result);
        });
    }

    fn post_browser_op_done(
        hwnd_raw: isize,
        pane: usize,
        op_name: &str,
        result: Result<String, String>,
    ) {
        if hwnd_raw == 0 {
            return;
        }
        let payload = Box::new(BrowserOpPayload {
            pane,
            op_name: op_name.to_string(),
            result,
        });
        let raw_ptr = Box::into_raw(payload);
        let posted = unsafe {
            PostMessageW(
                HWND(hwnd_raw as *mut core::ffi::c_void),
                MSG_BROWSER_OP_DONE,
                WPARAM(0),
                LPARAM(raw_ptr as isize),
            )
        };
        if posted.is_err() {
            unsafe {
                drop(Box::from_raw(raw_ptr));
            }
        }
    }

    fn on_browser_op_done(&mut self, payload: BrowserOpPayload) {
        match &payload.result {
            Ok(detail) => {
                crate::platform::console::log_event(
                    "BROWSER",
                    &format!("{} succeeded: {}", payload.op_name, detail),
                );
                let p = payload.pane.min(1);
                self.browser_refresh_pane(p);
                if self.browser_dual_pane {
                    let other = 1 - p;
                    if !self.browser_panes[other].path.is_empty()
                        && self.browser_panes[other].path.eq_ignore_ascii_case(&self.browser_panes[p].path)
                    {
                        self.browser_refresh_pane(other);
                    }
                }
            }
            Err(err) => {
                let msg = crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("browser.op.error"),
                    &[err],
                );
                crate::platform::console::log_event("BROWSER", &msg);
                if !self.self_test_mode && !self.unattended && !self.hwnd.is_invalid() {
                    dialogs::show_error(self.hwnd, &msg);
                }
            }
        }
    }

    fn fluent_queue_rows(&self) -> Vec<FluentQueueRow> {
        // Single Source of Truth: entry index 0 belongs exclusively to the Hero Card whenever
        // items exist, and completed/failed/canceled entries never duplicate back into Pending Queue.
        let status = self.current_job_status();
        let skip = usize::from(!self.entries.is_empty());
        let needle = self.search_query.trim().to_lowercase();
        let mut rows: Vec<FluentQueueRow> = self.entries
            .iter()
            .enumerate()
            .skip(skip)
            .filter(|(entry_idx, entry)| {
                if status.is_terminal() {
                    let st = self
                        .entry_states
                        .get(*entry_idx)
                        .copied()
                        .unwrap_or(ItemState::Done);
                    if !matches!(st, ItemState::Pending | ItemState::Queued) {
                        return false;
                    }
                }
                needle.is_empty() || entry.path.to_lowercase().contains(&needle)
            })
            .map(|(entry_idx, entry)| {
                let verified = self
                    .entry_item_ids
                    .get(entry_idx)
                    .map(|ids| {
                        !ids.is_empty()
                            && ids
                                .iter()
                                .all(|id| self.item_verified.get(id).copied().unwrap_or(false))
                    })
                    .unwrap_or(false);
                FluentQueueRow {
                    name: leaf_name(&entry.path),
                    detail: entry.path.clone(),
                    size_text: format_bytes_for_ui(entry.size),
                    status: crate::ui::i18n::tf("fluent.queue.waiting").to_owned(),
                    verified,
                    is_dir: entry.is_directory,
                    source_path: entry.path.clone(),
                }
            })
            .collect();
        let waiting_badge = crate::ui::i18n::tf("transfer.waiting_badge");
        for batch in &self.pending_batches {
            let first_path = batch.sources.first().cloned().unwrap_or_default();
            let first = leaf_name(&first_path);
            let title = if batch.sources.len() > 1 {
                format!("#{} {} (+{})", batch.id, first, batch.sources.len() - 1)
            } else {
                format!("#{} {}", batch.id, first)
            };
            let detail = format!("{} → {}", first_path, batch.destination);
            if !needle.is_empty()
                && !title.to_lowercase().contains(&needle)
                && !detail.to_lowercase().contains(&needle)
            {
                continue;
            }
            rows.push(FluentQueueRow {
                name: title,
                detail,
                size_text: format!("{} items", batch.sources.len()),
                status: waiting_badge.to_owned(),
                verified: false,
                is_dir: batch.first_is_dir,
                source_path: first_path,
            });
        }
        rows
    }

    fn on_size(&mut self, width_px: i32, height_px: i32) {
        self.hide_tooltip();
        let maximized = self.is_maximized();
        update_maximized_dwm_chrome(self.hwnd, maximized);
        self.renderer.set_dirty_rect(None);
        self.renderer
            .on_size(width_px.max(0) as u32, height_px.max(0) as u32);
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        self.ensure_focused_row_visible();
        if self.is_minimized() {
            // Owned popups are not hidden by minimize on every Windows build, so hide it here.
            self.show_embedded_settings(false);
        } else {
            self.refresh_settings_view();
        }
        self.invalidate();
    }

    fn on_dpi_changed(&mut self, new_dpi: u32, suggested: RECT) {
        self.hide_tooltip();
        self.dpi = if new_dpi == 0 { 96 } else { new_dpi };
        if !self.tooltip.is_invalid() {
            // SAFETY: the tooltip is live; the width is in pixels.
            unsafe {
                let _ = SendMessageW(
                    self.tooltip,
                    TTM_SETMAXTIPWIDTH,
                    WPARAM(0),
                    LPARAM(theme::px(640.0, self.dpi) as isize),
                );
            }
        }
        self.renderer.on_dpi_changed(self.dpi, self.hwnd);
        self.update_edit_font();
        self.rebuild_edit_brush();

        let (minimum_width, minimum_height) = minimum_window_size(self.hwnd, self.dpi);
        let mut width = suggested.right - suggested.left;
        let mut height = suggested.bottom - suggested.top;
        if width <= 0 || height <= 0 {
            // DWM had no usable suggestion: keep the compact 800x540 DIP design at the new scale.
            width = theme::dip_to_px(800.0, self.dpi).round() as i32;
            height = theme::dip_to_px(540.0, self.dpi).round() as i32;
        }
        width = width.max(minimum_width);
        height = height.max(minimum_height);
        let work = get_window_work_area(self.hwnd).unwrap_or(RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        });
        width = width.min(work.right - work.left);
        height = height.min(work.bottom - work.top);
        let left = suggested
            .left
            .clamp(work.left, (work.right - width).max(work.left));
        let top = suggested
            .top
            .clamp(work.top, (work.bottom - height).max(work.top));
        // SAFETY: the window is live; the new geometry is in screen pixels.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                left,
                top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        self.ensure_focused_row_visible();
        if self.is_minimized() {
            // Owned popups are not hidden by minimize on every Windows build, so hide it here.
            self.show_embedded_settings(false);
        } else {
            self.refresh_settings_view();
        }
        self.invalidate();
    }

    /// Cancels and joins the engine while pumping messages; returns false on timeout (the caller
    /// must not destroy the engine under live workers). Port of `MainWindow::StopEngineBounded`.
    fn stop_engine_bounded(&mut self) -> bool {
        self.shutdown_timed_out = false;
        // Temporarily move the engine out so the wait loop can pump window messages (which
        // re-enter `self`) without a second mutable borrow of the field.
        let Some(mut engine) = self.engine.take() else {
            self.running = false;
            self.paused = false;
            return true;
        };
        if engine.is_running() {
            engine.cancel();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut joined = false;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            let slice = remaining.min(Duration::from_millis(50));
            if engine.wait_for(slice) {
                joined = true;
                break;
            }
            self.pump_pending_messages();
        }
        if !joined {
            joined = engine.wait_for(Duration::from_millis(0));
        }
        self.running = false;
        self.paused = false;
        self.engine = Some(engine);
        if !joined {
            // Surface the timeout instead of pretending the shutdown was clean (UI-1).
            self.shutdown_timed_out = true;
        }
        joined
    }

    /// Dispatches already-queued messages without blocking (used by the bounded close wait).
    fn pump_pending_messages(&mut self) {
        let mut message = MSG::default();
        let mut dispatched = 0;
        // SAFETY: the standard peek loop; `message` is a live out-parameter.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    // Re-post the quit once so the main loop still terminates.
                    PostQuitMessage(message.wParam.0 as i32);
                    break;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
                dispatched += 1;
                if dispatched >= 64 {
                    break; // stay responsive but yield back to the wait loop
                }
            }
        }
    }

    /// Re-enumerates the volumes and their free space.
    ///
    /// Both are cached: `GetVolumeInformationW` / `GetDiskFreeSpaceExW` can block for seconds on a
    /// disconnected network drive, so they must never run per frame from `build_ui_model`.
    fn refresh_drive_cache(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        if self.drive_refresh_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let in_flight = Arc::clone(&self.drive_refresh_in_flight);
        std::thread::spawn(move || {
            let drives = crate::platform::drives::enumerate_drives();
            let mut free = HashMap::new();
            for drive in &drives {
                if !drive.ready || matches!(drive.kind, "Cloud" | "Network") {
                    continue;
                }
                let root = format!("{}:\\", drive.letter);
                if let Some(avail) = crate::platform::disk_space::get_available_free_space(&root) {
                    free.insert(drive.letter, avail);
                }
            }
            in_flight.store(false, Ordering::Release);
            let payload = Box::new(DriveRefreshPayload { drives, free });
            let raw_ptr = Box::into_raw(payload);
            // SAFETY: hwnd_raw is the live main window; if PostMessageW fails, reclaim raw_ptr.
            let posted = unsafe {
                PostMessageW(
                    HWND(hwnd_raw as *mut core::ffi::c_void),
                    MSG_DRIVES_REFRESHED,
                    WPARAM(0),
                    LPARAM(raw_ptr as isize),
                )
            };
            if posted.is_err() {
                // SAFETY: PostMessageW rejected raw_ptr, so ownership remained here.
                unsafe {
                    drop(Box::from_raw(raw_ptr));
                }
            }
        });
    }

    fn set_console_drawer_open(&mut self, open: bool) {
        self.console_open = open;
        if !self.hwnd.is_invalid() {
            // SAFETY: hwnd is live; CONSOLE_POLL_TIMER_ID only triggers lightweight generation checks.
            unsafe {
                if open {
                    let _ = SetTimer(self.hwnd, CONSOLE_POLL_TIMER_ID, 500, None);
                } else {
                    let _ = KillTimer(self.hwnd, CONSOLE_POLL_TIMER_ID);
                }
            }
        }
        if open {
            self.sync_console_drawer();
        }
        self.compute_layout_internal();
        if self.fluent_sidebar_tab == TAB_SETTINGS && !self.settings_view.is_invalid() {
            self.position_settings_view(true);
        }
        self.update_edit_position();
        self.update_search_edit_position();
        self.create_menu_bar();
        if !self.reduced_motion {
            self.start_motion(200);
        } else {
            self.console_anim_t = if open { 1.0 } else { 0.0 };
        }
        self.invalidate();
    }

    fn sync_console_drawer(&mut self) {
        let gen = crate::platform::console::log_generation();
        if gen == self.console_log_gen {
            return;
        }
        let max_lines = (theme::height(self.layout.console_drawer_body) / 16.0)
            .floor()
            .max(1.0) as usize;
        let was_at_bottom = self.console_lines.is_empty()
            || self.console_scroll + max_lines >= self.console_lines.len();
        let lines = crate::platform::console::get_recent_events();
        self.console_lines = Arc::new(lines);
        self.console_log_gen = gen;
        let max_scroll = self.console_lines.len().saturating_sub(max_lines);
        self.console_scroll = if was_at_bottom {
            max_scroll
        } else {
            self.console_scroll.min(max_scroll)
        };
    }

    fn on_setting_change(&mut self) {
        self.hide_tooltip();
        self.cached_system_dark = is_system_dark_mode();
        self.refresh_accessibility_settings();
        self.refresh_drive_cache();
        let dpi = query_window_dpi(self.hwnd);
        if dpi != 0 && dpi != self.dpi {
            let mut current = RECT::default();
            // SAFETY: the window is live; RECT is an out-parameter.
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut current);
            }
            self.on_dpi_changed(dpi, current);
        } else {
            self.compute_layout_internal();
            self.update_edit_position();
            self.update_search_edit_position();
            self.invalidate();
        }
    }

    fn on_initial_layout(&mut self) {
        self.hide_tooltip();
        let dpi = query_window_dpi(self.hwnd);
        if dpi != 0 && dpi != self.dpi {
            let mut current = RECT::default();
            // SAFETY: the window is live; RECT is an out-parameter.
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut current);
            }
            self.on_dpi_changed(dpi, current);
        } else {
            self.compute_layout_internal();
            self.update_edit_position();
            self.update_search_edit_position();
            self.invalidate();
        }
        // Optional silent startup update check (never blocks transfers). The app never touches the
        // network at startup unless `checkForUpdates` is on and a source is configured; the
        // `--selftest` harness is excluded too. The source is only resolved when the setting allows
        // it, so a disabled setting does no licence/server work either.
        let check_updates =
            self.settings.check_for_updates && !self.self_test_mode && !self.unattended;
        let has_update_source = check_updates && self.update_origin().is_some();
        if !self.startup_update_check_done
            && should_check_for_updates_at_startup(
                self.settings.check_for_updates,
                has_update_source,
                self.self_test_mode,
            )
        {
            self.startup_update_check_done = true;
            self.check_for_updates(false);
        }
        // Post-update "What's New" window: automatically opens once when upgrading to a newer version.
        if !self.self_test_mode && !self.unattended {
            let cur_ver = env!("CARGO_PKG_VERSION");
            if self.settings.last_seen_version.is_empty() {
                self.settings.last_seen_version = cur_ver.to_owned();
                let _ = self.settings.save();
            } else if self.settings.last_seen_version != cur_ver {
                self.settings.last_seen_version = cur_ver.to_owned();
                let _ = self.settings.save();
                crate::ui::whats_new_dialog::show_whats_new_dialog(
                    self.hwnd,
                    self.is_dark(),
                    self.dpi,
                );
            }
        }
    }

    fn apply_settings_to_ui(&mut self) {
        let requested_mode =
            crate::platform::gpu_compute::ComputeMode::parse(&self.settings.render_mode);
        // Latch the active render/compute pipeline once on startup so CPU mode starts cleanly
        // with zero GPU/DXGI target creation, and switching mode in Settings waits for Restart.
        if self.active_render_mode.is_none() {
            self.active_render_mode = Some(requested_mode);
            crate::platform::gpu_compute::set_compute_mode(requested_mode);
            self.renderer.set_render_mode(requested_mode);
        }
        crate::core::engine::set_ftp_resume_uploads(self.settings.ftp_resume_uploads);
        self.theme_mode = match self.settings.theme_mode.as_str() {
            "dark" => ThemeMode::Dark,
            "light" => ThemeMode::Light,
            _ => ThemeMode::System,
        };
        crate::ui::fluent_dialog::set_ui_dark_mode(self.is_dark());
        crate::ui::fluent_dialog::set_ui_sounds_enabled(self.settings.play_sounds);
        // `speedDisplayMode` + the three "Shows current speed in TransRate" toggles decide which
        // readout the status strip shows (a disabled readout falls back to the total throughput).
        self.speed_display = crate::platform::speed::SpeedDisplay::resolve(
            self.settings.speed_display_mode,
            self.settings.speed_src_enabled,
            self.settings.speed_dest_enabled,
            self.settings.speed_both_enabled,
        );
        self.worker_setting = self.settings.workers.clamp(0, theme::K_STEPPER_MAX as i32);
        self.options.workers = self.worker_setting;
        self.options.buffer_bytes = self.settings.buffer_bytes as usize;
        self.options.small_file_bytes = self.settings.small_file_bytes as usize;
        self.options.verify = self.settings.verify_by_default || self.transfer_mode.is_verify();
        self.options.preserve_timestamps = self.settings.preserve_timestamps;
        self.options.preserve_attributes = self.settings.preserve_attributes;
        self.options.preserve_acl = self.settings.preserve_acl;
        self.options.preserve_owner = self.settings.preserve_owner;
        self.options.retry_count = self.settings.retry_count;
        self.options.retry_delay_ms = self.settings.retry_delay_ms;
        self.options.conflict = self.settings.default_conflict_policy;
        self.options.speed_limit_bytes_per_sec = self.settings.speed_limit_bytes_per_sec;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_speed_limit(self.settings.speed_limit_bytes_per_sec);
        }
        self.policy_index = match self.settings.default_conflict_policy {
            ConflictPolicy::Skip => 1,
            ConflictPolicy::Rename => 2,
            _ => 0,
        };
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    if self.settings.always_on_top {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        self.rebuild_edit_brush();
        self.update_menu_state();
        if !self.edit.is_invalid() {
            unsafe {
                let _ = InvalidateRect(self.edit, None, BOOL(1));
            }
        }
        if !self.settings.custom_font_name.is_empty() || self.settings.custom_font_size > 0 {
            self.renderer.set_custom_font(&self.settings.custom_font_name, self.settings.custom_font_size);
        }
    }

    fn px(&self, dip: i32) -> i32 {
        let dpi = if self.dpi == 0 { 96 } else { self.dpi };
        (dip * dpi as i32 + 48) / 96
    }

    /// Screen-pixel rectangle the settings window occupies.
    /// Computes the embedded `WS_CHILD` Settings view rectangle in client pixels of `self.hwnd`
    /// so Windows DWM taskbar thumbnails and Alt+Tab live previews composite Settings natively.
    fn settings_content_rect_px(&self) -> (i32, i32, i32, i32) {
        let mut rc = RECT::default();
        // SAFETY: the window is live; rc is an out-parameter.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.hwnd, &mut rc);
        }
        let resize_inset = if self.is_maximized() {
            0
        } else {
            self.px(K_RESIZE_BORDER_DIP as i32)
        };
        let x = self.px(self.layout.sidebar.right.max(0.0) as i32).max(resize_inset);
        let y = self.px(theme::K_FLUENT_TITLE_BAR_HEIGHT as i32);
        let bottom = if self.console_open && !theme::is_empty(self.layout.console_drawer) {
            self.px((self.layout.console_drawer.top - 4.0).max(0.0) as i32)
                .min(rc.bottom - resize_inset)
        } else {
            rc.bottom - resize_inset
        };
        let w = (rc.right - rc.left - x - resize_inset).max(1);
        let h = (bottom - rc.top - y).max(1);
        (x, y, w, h)
    }

    /// Moves the settings window onto the current layout, optionally repainting it.
    fn position_settings_view(&mut self, repaint: bool) {
        if self.settings_view.is_invalid() {
            return;
        }
        let (x, y, w, h) = self.settings_content_rect_px();
        let scale = if self.dpi == 0 { 1.0 } else { self.dpi as f32 / 96.0 };
        let slide_px = if self.settings_anim_active && !self.reduced_motion {
            let eased = 1.0 - (1.0 - self.settings_anim_t.clamp(0.0, 1.0)).powi(3);
            ((1.0 - eased) * 16.0 * scale).round() as i32
        } else {
            0
        };
        // SAFETY: the settings window is live; the rectangle is in screen pixels.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                self.settings_view,
                x + slide_px,
                y,
                w,
                h,
                repaint,
            );
        }
    }

    /// Invalidates the settings window and every descendant so each child paints.
    fn repaint_settings_tree(&self) {
        if self.settings_view.is_invalid() {
            return;
        }
        // SAFETY: the settings window is live; the callback only invalidates live child handles.
        unsafe {
            let _ = InvalidateRect(self.settings_view, None, BOOL(1));
            let _ = EnumChildWindows(self.settings_view, Some(invalidate_child_proc), LPARAM(0));
        }
    }

    fn rebuild_settings_view_if_stale(&mut self) {
        if self.settings_view.is_invalid() {
            return;
        }
        let cur_lang = crate::ui::i18n::current_language();
        let cur_dark = self.is_dark();
        if self.settings_view_lang == Some(cur_lang) && self.settings_view_dark == cur_dark {
            return;
        }
        let active_page = SettingsDialog::current_page(self.settings_view);
        // SAFETY: self.settings_view is live and owned by this window.
        unsafe {
            let _ = DestroyWindow(self.settings_view);
        }
        self.settings_view = HWND(std::ptr::null_mut());
        self.settings_view_lang = None;
        if self.fluent_sidebar_tab == TAB_SETTINGS {
            self.show_embedded_settings(true);
            if active_page > 0 && !self.settings_view.is_invalid() {
                SettingsDialog::reveal_setting(self.settings_view, active_page, 0);
            }
        }
    }

    /// Retranslates the embedded settings view in place after a language switch without closing
    /// Settings or rebuilding unvisited pages.
    fn close_settings_view_after_language_change(&mut self) {
        self.site_ws.status_text.clear();
        self.lan_ws.firewall = crate::net_transfer::firewall::check_inbound_firewall_status_for_port(
            self.lan_ws.active_port,
        );
        register_supercopy_jump_list();
        if self.settings_view.is_invalid() {
            return;
        }
        crate::ui::settings_dialog::SettingsDialog::retranslate_embedded(self.settings_view);
        self.settings_view_lang = Some(crate::ui::i18n::current_language());
    }

    fn hide_settings_inline_edit(&mut self, commit: bool) {
        if !self.settings_inline_edit.is_invalid() {
            if commit && self.d2d_settings.editing_id.is_some() {
                let text = Self::get_child_edit_text(self.settings_inline_edit);
                let action = self
                    .d2d_settings
                    .commit_inline_edit(&text, &mut self.settings);
                self.handle_settings_action(action);
            } else {
                self.d2d_settings.editing_id = None;
            }
            unsafe {
                let _ = ShowWindow(self.settings_inline_edit, SW_HIDE);
                let _ = SetFocus(self.hwnd);
            }
        } else {
            self.d2d_settings.editing_id = None;
        }
    }

    fn handle_settings_action(&mut self, action: crate::ui::settings_view::SettingsAction) {
        use crate::ui::settings_view::SettingsAction;
        match action {
            SettingsAction::None => {}
            SettingsAction::Back => {
                self.hide_settings_inline_edit(true);
                self.d2d_settings.open_dropdown = None;
                self.navigate_to(TAB_TRANSFERS);
            }
            SettingsAction::EndInlineEdit => {
                self.hide_settings_inline_edit(true);
            }
            SettingsAction::StartInlineEdit {
                rect_dip,
                initial_text,
                ..
            } => {
                let scale = if self.dpi == 0 {
                    1.0
                } else {
                    self.dpi as f32 / 96.0
                };
                let x = (rect_dip[0] * scale).round() as i32;
                let y = (rect_dip[1] * scale).round() as i32;
                let w = ((rect_dip[2] - rect_dip[0]) * scale).round().max(40.0) as i32;
                let h = ((rect_dip[3] - rect_dip[1]) * scale).round().max(20.0) as i32;
                if self.settings_inline_edit.is_invalid() {
                    let class = to_wide("EDIT");
                    let edit = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR::from_raw(class.as_ptr()),
                            PCWSTR::null(),
                            WINDOW_STYLE(
                                WS_CHILD.0
                                    | WS_TABSTOP.0
                                    | ES_AUTOHSCROLL as u32
                                    | ES_LEFT as u32,
                            ),
                            x,
                            y,
                            w,
                            h,
                            Some(&self.hwnd),
                            None,
                            Some(&self.instance),
                            None,
                        )
                    }
                    .unwrap_or_default();
                    self.settings_inline_edit = edit;
                    if !edit.is_invalid() {
                        if !self.edit_font.is_invalid() {
                            unsafe {
                                let _ = SendMessageW(
                                    edit,
                                    WM_SETFONT,
                                    WPARAM(self.edit_font.0 as usize),
                                    LPARAM(1),
                                );
                            }
                        }
                    }
                }
                if !self.settings_inline_edit.is_invalid() {
                    Self::set_child_edit_text(self.settings_inline_edit, &initial_text);
                    unsafe {
                        let _ = MoveWindow(self.settings_inline_edit, x, y, w, h, true);
                        let _ = ShowWindow(self.settings_inline_edit, SW_SHOW);
                        let _ = SetFocus(self.settings_inline_edit);
                        let _ = SendMessageW(
                            self.settings_inline_edit,
                            0x00B1, // EM_SETSEL
                            WPARAM(0),
                            LPARAM(-1),
                        );
                    }
                }
            }
            SettingsAction::Changed {
                render_mode_changed,
                language_changed,
                theme_changed,
            } => {
                let _ = self.settings.save();
                if language_changed {
                    let lang = crate::ui::i18n::Language::from_code(&self.settings.language);
                    crate::ui::i18n::set_current_language(lang);
                }
                if theme_changed {
                    self.theme_mode = match self.settings.theme_mode.as_str() {
                        "light" => ThemeMode::Light,
                        "dark" => ThemeMode::Dark,
                        _ => ThemeMode::System,
                    };
                    self.renderer.set_custom_font(
                        &self.settings.custom_font_name,
                        self.settings.custom_font_size,
                    );
                }
                if render_mode_changed {
                    let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(
                        crate::ui::i18n::t("render_mode.restart.title"),
                        crate::ui::i18n::t("render_mode.restart.body"),
                    )
                    .button(crate::ui::i18n::t("render_mode.restart.later"), false)
                    .button(crate::ui::i18n::t("render_mode.restart.now"), true);
                    let restart_now = crate::ui::fluent_dialog::show_fluent_message(
                        self.hwnd,
                        &spec,
                        self.is_dark(),
                        self.dpi,
                    ) == Some(1);
                    if restart_now {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).spawn();
                            unsafe {
                                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                        }
                    }
                }
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.invalidate();
            }
            SettingsAction::ShellInstall => {
                let msg = match crate::platform::shell::ShellIntegration::install_with_settings(
                    &self.settings,
                ) {
                    Ok(_) => crate::ui::i18n::t("settings.integration.status_installed").to_owned(),
                    Err(e) => e,
                };
                self.d2d_settings.shell_installed =
                    crate::platform::shell::ShellIntegration::is_installed();
                self.d2d_settings.status_text = msg;
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.invalidate();
            }
            SettingsAction::ShellUninstall => {
                let msg = match crate::platform::shell::ShellIntegration::uninstall() {
                    Ok(()) => {
                        crate::ui::i18n::t("settings.integration.status_not_installed").to_owned()
                    }
                    Err(e) => e,
                };
                self.d2d_settings.shell_installed =
                    crate::platform::shell::ShellIntegration::is_installed();
                self.d2d_settings.status_text = msg;
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.invalidate();
            }
            SettingsAction::DownloadCloudflared => {
                if self.d2d_settings.cf_downloading {
                    return;
                }
                // Pre-check: if cloudflared is already installed, report ready path instead of re-downloading.
                if let Some(existing) = crate::net_transfer::tunnel::find_cloudflared_binary() {
                    let path_str = existing.display().to_string();
                    let ready = format!(
                        "{}: {}",
                        crate::ui::i18n::tf("settings.lan.cf_installed"),
                        path_str
                    );
                    self.d2d_settings.cf_installed_path = Some(path_str);
                    self.d2d_settings.cf_status_detail = ready.clone();
                    self.d2d_settings.status_text = ready.clone();
                    crate::platform::console::log_event("LAN", &format!("Pre-check: {ready}"));
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                    return;
                }
                self.d2d_settings.cf_downloading = true;
                self.d2d_settings.cf_status_detail = "Downloading cloudflared...".to_owned();
                self.d2d_settings.status_text = "Downloading cloudflared...".to_owned();
                crate::platform::console::log_event("LAN", "Starting cloudflared runtime download...");
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.invalidate();
                let slot = self.settings_async_status.clone();
                let hwnd_raw = self.hwnd.0 as usize;
                std::thread::spawn(move || {
                    let post_update =
                        |status: Option<String>, dl: Option<bool>, detail: Option<String>| {
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some((status, dl, detail));
                            }
                            unsafe {
                                let _ = PostMessageW(
                                    HWND(hwnd_raw as *mut core::ffi::c_void),
                                    WM_APP + 60,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        };
                    crate::ui::ffi_safety::run_worker_guarded(
                        "d2d_settings_download_cloudflared",
                        |err| {
                            let msg = format!("cloudflared download failed: {err}");
                            crate::platform::console::log_event("LAN", &msg);
                            post_update(Some(msg.clone()), Some(false), Some(msg));
                        },
                        || {
                            let last_tick = std::sync::Mutex::new(std::time::Instant::now());
                            let res = crate::net_transfer::tunnel::download_cloudflared_via_winhttp(
                                |done, total| {
                                    if let Ok(mut t0) = last_tick.lock() {
                                        if t0.elapsed().as_millis() < 120 && done < total {
                                            return;
                                        }
                                        *t0 = std::time::Instant::now();
                                    }
                                    let done_mb = done as f64 / (1024.0 * 1024.0);
                                    let msg = if total > 0 {
                                        let total_mb = total as f64 / (1024.0 * 1024.0);
                                        let pct = ((done as f64 / total as f64) * 100.0)
                                            .clamp(0.0, 100.0);
                                        format!(
                                            "Downloading cloudflared... {pct:.0}% ({done_mb:.1} / {total_mb:.1} MB)"
                                        )
                                    } else {
                                        format!("Downloading cloudflared... {done_mb:.1} MB")
                                    };
                                    post_update(Some(msg.clone()), Some(true), Some(msg));
                                },
                            );
                            match res {
                                Ok(path) => {
                                    let ready = format!(
                                        "{}: {}",
                                        crate::ui::i18n::tf("settings.lan.cf_installed"),
                                        path.display()
                                    );
                                    crate::platform::console::log_event("LAN", &ready);
                                    post_update(Some(ready.clone()), Some(false), Some(ready));
                                }
                                Err(err) => {
                                    let msg = format!("cloudflared download failed: {err}");
                                    crate::platform::console::log_event("LAN", &msg);
                                    post_update(Some(msg.clone()), Some(false), Some(msg));
                                }
                            }
                        },
                    );
                });
            }
            SettingsAction::OpenLegacyAdvanced => {
                let mut draft = self.settings.clone();
                let dark = self.is_dark();
                if SettingsDialog::show(self.hwnd, self.instance, &mut draft, self.dpi, dark) {
                    self.settings = draft;
                    let _ = self.settings.save();
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                }
            }
            SettingsAction::ShellElevate => {
                if !crate::platform::security::is_process_elevated()
                    && crate::platform::security::relaunch_elevated(&[
                        "--tab",
                        "settings",
                        "--settings-page",
                        "5",
                    ])
                {
                    self.exit_application();
                }
            }
            SettingsAction::ReopenWelcomeWizard => {
                self.settings.has_completed_welcome = false;
                let _ = self.settings.save();
                self.d2d_settings.status_text =
                    crate::ui::i18n::t("settings.general.welcome").to_owned();
                self.invalidate();
            }
            SettingsAction::BrowseDefaultDest => {
                if let Some(folder) = dialogs::browse_for_folder(self.hwnd) {
                    self.settings.default_destination_dir = folder;
                    let _ = self.settings.save();
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                }
            }
            SettingsAction::BrowseExcludeFiles => {
                if let Some(updated) = crate::ui::list_editor_dialog::show_pattern_list_editor(
                    self.hwnd,
                    crate::ui::i18n::t("settings.filter.exclude_files"),
                    &self.settings.filter_exclude_files,
                    false,
                    self.is_dark(),
                ) {
                    self.settings.filter_exclude_files = updated;
                    let _ = self.settings.save();
                    self.d2d_settings.saved_flash_t = 1.0;
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                }
                unsafe {
                    let _ = SetFocus(self.hwnd);
                }
                self.invalidate();
            }
            SettingsAction::BrowseExcludeFolders => {
                if let Some(updated) = crate::ui::list_editor_dialog::show_pattern_list_editor(
                    self.hwnd,
                    crate::ui::i18n::t("settings.filter.exclude_folders"),
                    &self.settings.filter_exclude_folders,
                    true,
                    self.is_dark(),
                ) {
                    self.settings.filter_exclude_folders = updated;
                    let _ = self.settings.save();
                    self.d2d_settings.saved_flash_t = 1.0;
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                }
                unsafe {
                    let _ = SetFocus(self.hwnd);
                }
                self.invalidate();
            }
            SettingsAction::BrowseLogPath => {
                if let Some(folder) = dialogs::browse_for_folder(self.hwnd) {
                    let p = std::path::Path::new(&folder).join("supercopy.log");
                    self.settings.log_path = p.to_string_lossy().into_owned();
                    let _ = self.settings.save();
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                }
            }
            SettingsAction::OpenLogDir => {
                let dir = if self.settings.log_path.trim().is_empty() {
                    std::env::var("APPDATA")
                        .map(|a| std::path::PathBuf::from(a).join("SuperCopy"))
                        .unwrap_or_else(|_| std::env::temp_dir())
                } else {
                    std::path::Path::new(&self.settings.log_path)
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(std::env::temp_dir)
                };
                let _ = std::fs::create_dir_all(&dir);
                let _ = crate::platform::shell::reveal_in_explorer(
                    self.hwnd,
                    &dir.to_string_lossy(),
                );
            }
            SettingsAction::PickFilterDate { is_from, anchor_dip } => {
                let scale = if self.dpi == 0 {
                    1.0
                } else {
                    self.dpi as f32 / 96.0
                };
                let mut pt_tl = windows::Win32::Foundation::POINT {
                    x: (anchor_dip[0] * scale).round() as i32,
                    y: (anchor_dip[1] * scale).round() as i32,
                };
                let mut pt_br = windows::Win32::Foundation::POINT {
                    x: (anchor_dip[2] * scale).round() as i32,
                    y: (anchor_dip[3] * scale).round() as i32,
                };
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.hwnd, &mut pt_tl);
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.hwnd, &mut pt_br);
                }
                let anchor = RECT {
                    left: pt_tl.x,
                    top: pt_tl.y,
                    right: pt_br.x,
                    bottom: pt_br.y,
                };
                let cur = if is_from {
                    self.settings.filter_from_date.clone()
                } else {
                    self.settings.filter_to_date.clone()
                };
                if let Some(picked) = crate::ui::fluent_pickers::show_fluent_calendar_popup(
                    self.hwnd,
                    anchor,
                    &cur,
                    self.dpi,
                    self.is_dark(),
                ) {
                    if is_from {
                        self.settings.filter_from_date = picked;
                    } else {
                        self.settings.filter_to_date = picked;
                    }
                    let _ = self.settings.save();
                    self.d2d_settings.saved_flash_t = 1.0;
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                }
                unsafe {
                    let _ = SetFocus(self.hwnd);
                }
                self.invalidate();
            }
            SettingsAction::RefreshDrives => {
                self.refresh_drive_cache();
                self.d2d_settings.refresh_system_info_from_cache(
                    &self.drives_cache,
                    &self.lan_ws.firewall,
                );
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.invalidate();
            }
            SettingsAction::AddParallelDrives => {
                let letters = self.d2d_settings.selected_drives.clone();
                if letters.is_empty() {
                    self.d2d_settings.status_text =
                        crate::ui::i18n::t("settings.drive.select_first").to_owned();
                } else {
                    let mut existing =
                        crate::platform::drives::letters_from_string(&self.settings.parallel_drives);
                    for ch in letters {
                        if !existing.contains(&ch) {
                            existing.push(ch);
                        }
                    }
                    self.settings.parallel_drives =
                        crate::platform::drives::string_from_letters(&existing);
                    let _ = self.settings.save();
                    self.d2d_settings.saved_flash_t = 1.0;
                    self.d2d_settings.status_text.clear();
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                }
                self.invalidate();
            }
            SettingsAction::AddDriveGroup => {
                let letters = self.d2d_settings.selected_drives.clone();
                if letters.is_empty() {
                    self.d2d_settings.status_text =
                        crate::ui::i18n::t("settings.drive.select_first").to_owned();
                } else {
                    let non_physical = letters.iter().any(|ch| {
                        self.d2d_settings
                            .drive_entries
                            .iter()
                            .find(|e| e.letter.eq_ignore_ascii_case(ch))
                            .map(|e| matches!(e.kind, "Cloud" | "Virtual" | "Network"))
                            .unwrap_or(false)
                    });
                    if non_physical {
                        self.d2d_settings.status_text =
                            crate::ui::i18n::t("settings.drive.cloud_group_blocked").to_owned();
                    } else {
                        self.settings.drive_groups = crate::platform::drives::append_group(
                            &self.settings.drive_groups,
                            &letters,
                        );
                        let _ = self.settings.save();
                        self.d2d_settings.saved_flash_t = 1.0;
                        self.d2d_settings.status_text.clear();
                        self.d2d_settings
                            .build_snapshot(self.layout.client, &self.settings);
                    }
                }
                self.invalidate();
            }
            SettingsAction::ConfirmRestoreDefaults => {
                let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(
                    crate::ui::i18n::t("settings.restore_confirm.title"),
                    crate::ui::i18n::t("settings.restore_confirm.body"),
                )
                .button(crate::ui::i18n::t("settings.btn.cancel"), false)
                .button(crate::ui::i18n::t("settings.btn.restore"), true);
                let confirmed = crate::ui::fluent_dialog::show_fluent_message(
                    self.hwnd,
                    &spec,
                    self.is_dark(),
                    self.dpi,
                ) == Some(1);
                if confirmed {
                    self.settings = Settings::defaults();
                    let _ = self.settings.save();
                    let lang = crate::ui::i18n::Language::from_code(&self.settings.language);
                    crate::ui::i18n::set_current_language(lang);
                    self.theme_mode = ThemeMode::System;
                    self.renderer.set_custom_font("", 0);
                    self.d2d_settings.saved_flash_t = 1.0;
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.invalidate();
                }
            }
            SettingsAction::TestWebhook => {
                let url = self.settings.webhook_url.trim().to_owned();
                if url.is_empty() {
                    self.d2d_settings.status_text =
                        crate::ui::i18n::t("settings.auto.webhook_url").to_owned();
                } else {
                    self.d2d_settings.status_text =
                        crate::ui::i18n::t("settings.auto.webhook_test").to_owned();
                    let slot = self.settings_async_status.clone();
                    let hwnd_raw = self.hwnd.0 as usize;
                    std::thread::spawn(move || {
                        crate::ui::ffi_safety::run_worker_guarded(
                            "d2d_settings_webhook_test",
                            |_| {},
                            || {
                                let msg = match crate::platform::webhook::post_json(
                                    &url,
                                    r#"{"event":"test","source":"SuperCopy"}"#,
                                    10_000,
                                ) {
                                    Ok(code) => format!("Webhook OK (HTTP {code})"),
                                    Err(err) => format!("Webhook error: {err}"),
                                };
                                if let Ok(mut guard) = slot.lock() {
                                    *guard = Some((Some(msg), None, None));
                                }
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(hwnd_raw as *mut core::ffi::c_void),
                                        WM_APP + 60,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            },
                        );
                    });
                }
                self.invalidate();
            }
        }
    }

    fn show_embedded_settings(&mut self, show: bool) {
        // Pure Direct2D SwapChain1 Settings renders directly inside MainWindow's D2dBackend
        // (0 resting child HWNDs, full 60/120Hz animations, live FPS DEV HUD, 3-mode compliant).
        if !self.settings_view.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.settings_view, SW_HIDE);
            }
        }
        if show {
            self.d2d_settings.refresh_system_info_from_cache(
                &self.drives_cache,
                &self.lan_ws.firewall,
            );
            self.refresh_drive_cache();
            self.d2d_settings.page_enter_t = if self.reduced_motion { 1.0 } else { 0.0 };
            self.d2d_settings
                .build_snapshot(self.layout.client, &self.settings);
            self.d2d_settings.enter_keyboard_focus();
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
            self.start_motion(260);
            self.invalidate();
        } else {
            self.hide_settings_inline_edit(true);
            self.d2d_settings.open_dropdown = None;
        }
        return;
        #[allow(unreachable_code)]
        if show {
            let cur_lang = crate::ui::i18n::current_language();
            let is_dark = self.is_dark();
            if !self.settings_view.is_invalid()
                && (self.settings_view_lang != Some(cur_lang) || self.settings_view_dark != is_dark)
            {
                // SAFETY: self.settings_view is live; rebuild so all Win32 labels match the active language/theme.
                unsafe {
                    let _ = DestroyWindow(self.settings_view);
                }
                self.settings_view = HWND(std::ptr::null_mut());
                self.settings_view_lang = None;
            }
            if self.settings_view.is_invalid() {
                let (x, y, w, h) = self.settings_content_rect_px();
                self.settings_view = SettingsDialog::create_embedded(
                    self.hwnd,
                    self.instance,
                    &self.settings,
                    self.dpi,
                    is_dark,
                    RECT {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + h,
                    },
                );
                if self.settings_view.is_invalid() {
                    return;
                }
                self.settings_view_lang = Some(cur_lang);
                self.settings_view_dark = is_dark;
            }
            if self.reduced_motion {
                self.settings_anim_t = 1.0;
                self.settings_anim_active = false;
                self.position_settings_view(true);
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        self.settings_view,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                    );
                }
            } else {
                self.settings_anim_t = 0.0;
                self.settings_anim_opening = true;
                self.settings_anim_active = true;
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        self.settings_view,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                    );
                }
                self.position_settings_view(true);
                self.start_motion(180);
            }
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
                    self.settings_view,
                    None,
                    None,
                    windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                        | windows::Win32::Graphics::Gdi::RDW_ERASE
                        | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN
                        | windows::Win32::Graphics::Gdi::RDW_UPDATENOW,
                );
            }
            self.repaint_settings_tree();
            self.invalidate();
        } else if !self.settings_view.is_invalid() {
            // `settings_view` is a WS_CHILD inside a Direct2D parent: never apply WS_EX_LAYERED
            // to it (which freezes/clips DWM composition during maximize/restore animations).
            self.settings_anim_t = 0.0;
            self.settings_anim_opening = false;
            self.settings_anim_active = false;
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    self.settings_view,
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
    }
    fn navigate_to(&mut self, tab: u8) {
        self.hide_tooltip();
        self.search_open = false;
        self.composer_open = false;
        if tab != TAB_SETTINGS {
            self.show_embedded_settings(false);
        }
        self.fluent_sidebar_tab = tab;
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        if tab == TAB_SETTINGS {
            self.show_embedded_settings(true);
        } else if !self.reduced_motion {
            self.page_anim_t = 0.0;
            self.start_motion(220);
        }
        self.invalidate();
    }

    fn open_settings(&mut self) {
        self.hide_tooltip();
        if self.self_test_mode {
            return;
        }
        if self.running {
            self.show_info("Finish or cancel the current operation before changing settings.");
            return;
        }
        if self.fluent_sidebar_tab != TAB_SETTINGS {
            self.settings_return_tab = self.fluent_sidebar_tab;
        }
        self.navigate_to(TAB_SETTINGS);
    }

    /// Collapses or expands the sidebar (the hamburger's action).
    fn set_sidebar_collapsed(&mut self, collapsed: bool) {
        if self.sidebar_collapsed == collapsed {
            return;
        }
        self.sidebar_collapsed = collapsed;
        self.hide_tooltip();
        if self.reduced_motion {
            self.sidebar_anim_t = if collapsed { 0.0 } else { 1.0 };
        } else {
            self.start_motion(200);
        }
        self.compute_layout_internal();
        self.update_edit_position();
        self.update_search_edit_position();
        self.refresh_settings_view();
        self.invalidate();
    }

    /// Re-lays out and repaints the settings window after the shell's geometry changed.
    ///
    /// Moving the popup alone leaves the page and its cards partly unpainted (only the newly
    /// exposed background is erased), so the window is hidden and shown again at the new
    /// rectangle — the same sequence the first open uses.
    fn refresh_settings_view(&mut self) {
        if self.fluent_sidebar_tab != TAB_SETTINGS || self.settings_view.is_invalid() {
            return;
        }
        // Cancel any in-flight slide offset and resize/repaint in place without toggling
        // visibility (which previously triggered WS_EX_LAYERED + DWM maximize/restore corruption).
        self.settings_anim_active = false;
        self.settings_anim_t = 1.0;
        self.position_settings_view(true);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                self.settings_view,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
            );
            let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
                self.settings_view,
                None,
                None,
                windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                    | windows::Win32::Graphics::Gdi::RDW_ERASE
                    | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN
                    | windows::Win32::Graphics::Gdi::RDW_UPDATENOW,
            );
        }
    }

    /// Opens or closes the composer page and keeps every derived geometry in sync.
    ///
    /// The composer is the only place where the destination, the conflict policy, the copy options
    /// and the options rail live, so opening and closing it must always go through here.
    fn set_composer_open(&mut self, open: bool) {
        if self.composer_open == open {
            return;
        }
        self.composer_open = open;
        if self.running {
            if open {
                self.composer_draft_entries.clear();
                if self.composer_draft_destination.trim().is_empty() {
                    self.composer_draft_destination = self.destination.clone();
                }
                if !self.edit.is_invalid() {
                    let wide = to_wide(&self.composer_draft_destination);
                    unsafe {
                        let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                    }
                }
            } else if !self.edit.is_invalid() {
                let wide = to_wide(&self.destination);
                unsafe {
                    let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
        }
        self.hide_tooltip();
        self.compute_layout_internal();
        self.update_menu_state();
        self.update_edit_chrome();
        if !self.reduced_motion {
            self.page_anim_t = 0.0;
            self.start_motion(200);
        }
        self.invalidate();
    }

    pub fn recompute_filtered_indices(&mut self) {
        if self.filter_query.trim().is_empty() {
            self.filtered_indices.clear();
            return;
        }
        let q = self.filter_query.trim().to_lowercase();
        self.filtered_indices.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            let state = self.entry_states.get(i).copied().unwrap_or(ItemState::Pending);
            if matches_filter_item(entry, state, &q) {
                self.filtered_indices.push(i);
            }
        }
    }

    pub fn prompt_search_filter(&mut self) {
        self.hide_tooltip();
        let prompt_msg = "Enter search/filter query:\n- Filename or folder substring\n- Extension (e.g. *.pdf, ext:png)\n- Status (e.g. status:failed, status:done, status:skipped)\n\nLeave empty to clear filter.";
        if let Some(text) = crate::ui::dialogs::prompt_input(
            self.hwnd,
            "Filter / Search Files (Ctrl+F)",
            prompt_msg,
            &self.filter_query,
        ) {
            self.filter_query = text.trim().to_owned();
            self.recompute_filtered_indices();
            self.scroll_offset = 0;
            self.compute_layout_internal();
            self.invalidate();
        }
    }

    pub fn clear_search_filter(&mut self) {
        if !self.filter_query.is_empty() {
            self.filter_query.clear();
            self.recompute_filtered_indices();
            self.scroll_offset = 0;
            self.compute_layout_internal();
            self.invalidate();
        }
    }
}

/// True when `message` is a failure worth pinning to the main UI's detail line.
///
/// `show_info` also carries ordinary hints ("Add at least one file first."); those must not
/// replace the status line, while a real failure must stay visible after the dialog is dismissed.
fn looks_like_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    const MARKERS: [&str; 8] = [
        "fail",
        "error",
        "cannot",
        "could not",
        "unable",
        "failed",
        "失敗",
        "無法",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Recursively lists a WebDAV collection into job items under `dest_root`.
///
/// Mirrors the FTP recursive scan: breadth-first over collections so the local layout matches the
/// remote one, with the remote file URL as each item's source.
#[allow(clippy::too_many_arguments)]
// ---------------------------------------------------------------------------------------------
// Off-thread job building (directory scan + remote listing)
//
// `start_operation` used to call `path_utils::scan_directory*` and the remote listing calls
// inline, freezing the message pump on a large tree. The item list is now built by [`ScanWorker`]
// on its own thread; the worker only touches the shared [`ScanJobShared`] object and posts
// `MSG_SCAN_PROGRESS`/`MSG_SCAN_FINISHED` (AGENTS.md invariant 4). The UI thread starts the engine
// from `on_scan_finished` once the list is complete, or reports a cancelled/failed run.
// ---------------------------------------------------------------------------------------------

/// One selected source row, as the off-thread job builder needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanEntry {
    /// Normalized source path (local folder/file or a remote URL).
    pub path: String,
    /// Directory marker from the source list.
    pub is_directory: bool,
    /// Size for files (`0` for directories and remote entries).
    pub size: u64,
}

/// Everything the off-thread job builder needs, snapshotted on the UI thread.
#[derive(Debug, Clone)]
pub struct ScanRequest {
    /// Sources in list order (ids are allocated in this order, exactly as before).
    pub entries: Vec<ScanEntry>,
    /// Normalized destination (empty for Delete/Verify).
    pub normalized_destination: String,
    /// Copy or Move.
    pub kind: JobKind,
    /// Current transfer mode (delete/verify change what is scanned).
    pub transfer_mode: TransferMode,
    /// Include/exclude and size/date filters.
    pub filter: FileFilter,
    /// Symlink policy for directory scans.
    pub symlink_policy: SymlinkPolicy,
    /// `large_fetch` setting: enumerate with `FIND_FIRST_EX_LARGE_FETCH` (fast path on large
    /// directories, transparent fallback when unsupported).
    pub large_fetch: bool,
}

/// Result of one off-thread job build.
#[derive(Debug, Clone, Default)]
pub struct ScanOutcome {
    /// Items that passed the filters, in scan order.
    pub items: Vec<JobItem>,
    /// Per source entry: the ids of the included items it produced (list/undo bookkeeping).
    pub entry_ids: Vec<Vec<u64>>,
    /// Non-fatal problems (symlink loops, WebDAV/FTP listing failures) to surface to the user.
    pub issues: Vec<String>,
    /// Fatal problem: the run is reported as failed and the engine never starts.
    pub error: Option<String>,
    /// True when the user cancelled the listing.
    pub cancelled: bool,
}

/// UI-thread snapshot needed to start the engine once the off-thread job build finishes.
struct PendingScan {
    /// Normalized destination at start (the EDIT stays editable while scanning).
    normalized_destination: String,
    /// Destination is a remote URL (skips the local free-space precheck).
    dest_is_remote: bool,
    /// Transfer mode is Delete at start.
    is_delete_mode: bool,
    /// Transfer mode is Verify at start.
    is_verify_mode: bool,
    /// Number of source entries snapshotted into the scan request.
    entry_count: usize,
}

/// Builds the engine item list for `request` **without touching the UI**.
///
/// `cancel` is polled between items/directories; `progress` receives the global item count after
/// each emitted item (the caller throttles its `PostMessage` rate). The order and ids are the same
/// as the previous inline implementation: entries in list order, each entry's items in the scan
/// order of [`path_utils::scan_directory_with_policy_and_progress`].
pub fn build_job_items(
    request: &ScanRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> ScanOutcome {
    let is_delete_mode = request.transfer_mode.is_delete();
    let is_verify_mode = request.transfer_mode.is_verify();
    let normalized_destination = request.normalized_destination.as_str();
    let mut items: Vec<JobItem> = Vec::new();
    let mut entry_ids: Vec<Vec<u64>> = Vec::with_capacity(request.entries.len());
    let mut next_id = 0u64;
    let mut issues: Vec<String> = Vec::new();
    let mut outcome = ScanOutcome::default();

    for entry in &request.entries {
        if cancel.load(Ordering::Acquire) {
            outcome.cancelled = true;
            return outcome;
        }
        let mut scanned: Vec<JobItem> = Vec::new();
        if is_delete_mode || (is_verify_mode && normalized_destination.is_empty()) {
            let is_remote_ftp = is_transferable_remote(&entry.path);
            if is_remote_ftp {
                next_id += 1;
                scanned.push(JobItem {
                    id: next_id,
                    source: entry.path.clone(),
                    destination: String::new(),
                    size: entry.size,
                    kind: request.kind,
                    state: ItemState::Queued,
                    bytes_transferred: 0,
                    error_code: 0,
                    error_message: String::new(),
                    is_directory: entry.is_directory,
                    verified: false,
                });
            } else if entry.is_directory {
                path_utils::scan_directory_with_policy_and_progress_large_fetch(
                    &entry.path,
                    "",
                    request.kind,
                    request.symlink_policy,
                    &mut scanned,
                    &mut next_id,
                    Some(cancel),
                    &mut issues,
                    Some(&mut *progress),
                    request.large_fetch,
                );
                if cancel.load(Ordering::Acquire) {
                    outcome.cancelled = true;
                    return outcome;
                }
                next_id += 1;
                scanned.push(JobItem {
                    id: next_id,
                    source: entry.path.clone(),
                    destination: String::new(),
                    size: 0,
                    kind: request.kind,
                    state: ItemState::Queued,
                    bytes_transferred: 0,
                    error_code: 0,
                    error_message: String::new(),
                    is_directory: true,
                    verified: false,
                });
            } else if path_utils::file_exists(&entry.path) {
                next_id += 1;
                scanned.push(JobItem {
                    id: next_id,
                    source: entry.path.clone(),
                    destination: String::new(),
                    size: path_utils::get_file_size(&entry.path),
                    kind: request.kind,
                    state: ItemState::Queued,
                    bytes_transferred: 0,
                    error_code: 0,
                    error_message: String::new(),
                    is_directory: false,
                    verified: false,
                });
            }
        } else {
            let is_remote_ftp = is_transferable_remote(&entry.path);
            if is_remote_ftp {
                if path_utils::is_remote_destination_inside_source(&entry.path, normalized_destination) {
                    outcome.error =
                        Some("The destination cannot be inside the selected source folder.".to_owned());
                    return outcome;
                }
                let endpoint = crate::core::remote::RemoteEndpoint::parse(&entry.path);
                match endpoint {
                    crate::core::remote::RemoteEndpoint::WebDav { host, port, user, pass, path, use_ssl } => {
                        if let Some(ref u) = user {
                            if let Some(ref p) = pass {
                                crate::core::remote::remember_session_password(&host, port, u, p);
                            }
                        }
                        if entry.is_directory {
                            let base_folder_name = path_utils::get_file_name(&path);
                            let dest_root = if base_folder_name.is_empty() {
                                normalized_destination.to_owned()
                            } else {
                                path_utils::combine_path(normalized_destination, &base_folder_name)
                            };
                            match scan_webdav_tree(
                                &host,
                                port,
                                user.as_deref(),
                                pass.as_deref(),
                                &path,
                                use_ssl,
                                request.kind,
                                &dest_root,
                                &mut next_id,
                                cancel,
                                &mut *progress,
                            ) {
                                Ok(found) => scanned.extend(found),
                                Err(e) => {
                                    issues.push(crate::core::remote::mask_url_password(&e));
                                    next_id += 1;
                                    scanned.push(JobItem {
                                        id: next_id,
                                        source: entry.path.clone(),
                                        destination: dest_root,
                                        size: entry.size,
                                        kind: request.kind,
                                        state: ItemState::Queued,
                                        bytes_transferred: 0,
                                        error_code: 0,
                                        error_message: String::new(),
                                        is_directory: true,
                                        verified: false,
                                    });
                                }
                            }
                        } else {
                            next_id += 1;
                            let file_name = path_utils::get_file_name(&path);
                            scanned.push(JobItem {
                                id: next_id,
                                source: entry.path.clone(),
                                destination: path_utils::combine_path(
                                    normalized_destination,
                                    &file_name,
                                ),
                                size: entry.size,
                                kind: request.kind,
                                state: ItemState::Queued,
                                bytes_transferred: 0,
                                error_code: 0,
                                error_message: String::new(),
                                is_directory: false,
                                verified: false,
                            });
                        }
                        if cancel.load(Ordering::Acquire) {
                            outcome.cancelled = true;
                            return outcome;
                        }
                    }
                    crate::core::remote::RemoteEndpoint::Ftp { host, port, user, pass, path, use_ssl } => {
                        if entry.is_directory {
                            let base_folder_name = path_utils::get_file_name(&path);
                            let dest_root = if base_folder_name.is_empty() {
                                normalized_destination.to_owned()
                            } else {
                                path_utils::combine_path(normalized_destination, &base_folder_name)
                            };
                            let base_prefix = path.trim_end_matches(['/', '\\']).to_owned();
                            match crate::core::remote::FtpClient::new() {
                                Ok(client) => {
                                    match client.connect_with_options(
                                        &host,
                                        port,
                                        user.as_deref(),
                                        pass.as_deref(),
                                        use_ssl,
                                        crate::core::remote::site_connect_options(
                                            &host,
                                            port,
                                            user.as_deref(),
                                        ),
                                    ) {
                                        Ok(session) => {
                                            // The password never enters a URL: it is kept in the
                                            // session cache and resolved again at transfer time.
                                            if let Some(ref u) = user {
                                                if let Some(ref p) = pass {
                                                    crate::core::remote::remember_session_password(
                                                        &host, port, u, p,
                                                    );
                                                }
                                            }
                                            let auth_prefix = match user {
                                                Some(ref u) => format!(
                                                    "{}@",
                                                    crate::core::remote::percent_encode_userinfo(u)
                                                ),
                                                None => String::new(),
                                            };
                                            match session.list_directory_recursive(&path, cancel) {
                                                Ok(remote_files) => {
                                                    for (rel_path, file_entry) in remote_files {
                                                        if cancel.load(Ordering::Acquire) {
                                                            outcome.cancelled = true;
                                                            return outcome;
                                                        }
                                                        next_id += 1;
                                                        let file_url = format!(
                                                            "{}://{}{}{}{}",
                                                            if use_ssl { "ftps" } else { "ftp" },
                                                            auth_prefix,
                                                            host,
                                                            if (use_ssl && port == 990) || (!use_ssl && port == 21) {
                                                                String::new()
                                                            } else {
                                                                format!(":{}", port)
                                                            },
                                                            if rel_path.starts_with('/') { rel_path.clone() } else { format!("/{}", rel_path) }
                                                        );
                                                        let sub_rel = if !base_prefix.is_empty() && rel_path.starts_with(&base_prefix) {
                                                            rel_path[base_prefix.len()..].trim_start_matches(['/', '\\']).to_owned()
                                                        } else {
                                                            rel_path.trim_start_matches(['/', '\\']).to_owned()
                                                        };
                                                        let local_dest = if sub_rel.is_empty() {
                                                            dest_root.clone()
                                                        } else {
                                                            path_utils::combine_path(&dest_root, &sub_rel)
                                                        };
                                                        scanned.push(JobItem {
                                                            id: next_id,
                                                            source: file_url,
                                                            destination: local_dest,
                                                            size: file_entry.size,
                                                            kind: request.kind,
                                                            state: ItemState::Queued,
                                                            bytes_transferred: 0,
                                                            error_code: 0,
                                                            error_message: String::new(),
                                                            is_directory: file_entry.is_directory,
                                                            verified: false,
                                                        });
                                                        progress(next_id);
                                                    }
                                                }
                                                Err(error) => {
                                                    issues.push(crate::core::remote::mask_url_password(
                                                        &error,
                                                    ));
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            issues.push(crate::core::remote::mask_url_password(
                                                &error,
                                            ));
                                        }
                                    }
                                }
                                Err(error) => {
                                    issues.push(crate::core::remote::mask_url_password(&error));
                                }
                            }
                            if scanned.is_empty() {
                                next_id += 1;
                                scanned.push(JobItem {
                                    id: next_id,
                                    source: entry.path.clone(),
                                    destination: dest_root,
                                    size: 0,
                                    kind: request.kind,
                                    state: ItemState::Queued,
                                    bytes_transferred: 0,
                                    error_code: 0,
                                    error_message: String::new(),
                                    is_directory: true,
                                    verified: false,
                                });
                            }
                        } else {
                            next_id += 1;
                            let file_name = path_utils::get_file_name(&path);
                            scanned.push(JobItem {
                                id: next_id,
                                source: entry.path.clone(),
                                destination: path_utils::combine_path(
                                    normalized_destination,
                                    &file_name,
                                ),
                                size: entry.size,
                                kind: request.kind,
                                state: ItemState::Queued,
                                bytes_transferred: 0,
                                error_code: 0,
                                error_message: String::new(),
                                is_directory: false,
                                verified: false,
                            });
                        }
                        if cancel.load(Ordering::Acquire) {
                            outcome.cancelled = true;
                            return outcome;
                        }
                    }
                    crate::core::remote::RemoteEndpoint::Sftp { host, port, user, pass, path } => {
                        // The password never enters a URL: keep it in the session cache so
                        // `RemoteEndpoint::parse` resolves it again at transfer time.
                        if let Some(ref u) = user {
                            if let Some(ref p) = pass {
                                crate::core::remote::remember_session_password(&host, port, u, p);
                            }
                        }
                        if entry.is_directory {
                            let base_folder_name = path_utils::get_file_name(&path);
                            let dest_root = if base_folder_name.is_empty() {
                                normalized_destination.to_owned()
                            } else {
                                path_utils::combine_path(normalized_destination, &base_folder_name)
                            };
                            match scan_sftp_tree(
                                &host,
                                port,
                                user.as_deref(),
                                pass.as_deref(),
                                &path,
                                request.kind,
                                &dest_root,
                                &mut next_id,
                                cancel,
                                &mut *progress,
                            ) {
                                Ok(found) => scanned.extend(found),
                                Err(error) => {
                                    issues.push(crate::core::remote::mask_url_password(&error))
                                }
                            }
                            if scanned.is_empty() {
                                // Same fallback as the FTP arm: the entry stays visible (and the
                                // listing issue above explains why it is empty) instead of the
                                // run silently scanning to zero items.
                                next_id += 1;
                                scanned.push(JobItem {
                                    id: next_id,
                                    source: entry.path.clone(),
                                    destination: dest_root,
                                    size: entry.size,
                                    kind: request.kind,
                                    state: ItemState::Queued,
                                    bytes_transferred: 0,
                                    error_code: 0,
                                    error_message: String::new(),
                                    is_directory: true,
                                    verified: false,
                                });
                            }
                        } else {
                            next_id += 1;
                            scanned.push(JobItem {
                                id: next_id,
                                source: entry.path.clone(),
                                destination: path_utils::combine_path(
                                    normalized_destination,
                                    &path_utils::get_file_name(&path),
                                ),
                                size: entry.size,
                                kind: request.kind,
                                state: ItemState::Queued,
                                bytes_transferred: 0,
                                error_code: 0,
                                error_message: String::new(),
                                is_directory: false,
                                verified: false,
                            });
                        }
                        if cancel.load(Ordering::Acquire) {
                            outcome.cancelled = true;
                            return outcome;
                        }
                    }
                    crate::core::remote::RemoteEndpoint::Nfs3 {
                        host,
                        port,
                        mount_port,
                        export,
                        path,
                        uid,
                        gid,
                    } => {
                        if entry.is_directory {
                            let base_folder_name = path_utils::get_file_name(&path);
                            let dest_root = if base_folder_name.is_empty() {
                                normalized_destination.to_owned()
                            } else {
                                path_utils::combine_path(normalized_destination, &base_folder_name)
                            };
                            match scan_nfs_tree(
                                &host,
                                port,
                                mount_port,
                                &export,
                                &path,
                                uid,
                                gid,
                                request.kind,
                                &dest_root,
                                &mut next_id,
                                cancel,
                                &mut *progress,
                            ) {
                                Ok(found) => scanned.extend(found),
                                Err(error) => {
                                    issues.push(crate::core::remote::mask_url_password(&error))
                                }
                            }
                            if scanned.is_empty() {
                                // Same fallback as the SFTP/FTP arms (see above).
                                next_id += 1;
                                scanned.push(JobItem {
                                    id: next_id,
                                    source: entry.path.clone(),
                                    destination: dest_root,
                                    size: entry.size,
                                    kind: request.kind,
                                    state: ItemState::Queued,
                                    bytes_transferred: 0,
                                    error_code: 0,
                                    error_message: String::new(),
                                    is_directory: true,
                                    verified: false,
                                });
                            }
                        } else {
                            next_id += 1;
                            scanned.push(JobItem {
                                id: next_id,
                                source: entry.path.clone(),
                                destination: path_utils::combine_path(
                                    normalized_destination,
                                    &path_utils::get_file_name(&path),
                                ),
                                size: entry.size,
                                kind: request.kind,
                                state: ItemState::Queued,
                                bytes_transferred: 0,
                                error_code: 0,
                                error_message: String::new(),
                                is_directory: false,
                                verified: false,
                            });
                        }
                        if cancel.load(Ordering::Acquire) {
                            outcome.cancelled = true;
                            return outcome;
                        }
                    }
                    _ => {}
                }
            } else if entry.is_directory {
                let name = path_utils::get_file_name(&entry.path);
                let destination_root = if name.is_empty() {
                    normalized_destination.to_owned()
                } else {
                    path_utils::combine_path(normalized_destination, &name)
                };
                if path_utils::is_same_path(&entry.path, &destination_root)
                    || path_utils::is_destination_inside_source(&entry.path, &destination_root)
                {
                    outcome.error =
                        Some("The destination cannot be inside the selected source folder.".to_owned());
                    return outcome;
                }
                let issues_before = issues.len();
                path_utils::scan_directory_with_policy_and_progress_large_fetch(
                    &entry.path,
                    &destination_root,
                    request.kind,
                    request.symlink_policy,
                    &mut scanned,
                    &mut next_id,
                    Some(cancel),
                    &mut issues,
                    Some(&mut *progress),
                    request.large_fetch,
                );
                if cancel.load(Ordering::Acquire) {
                    outcome.cancelled = true;
                    return outcome;
                }
                // Emit the selected root directory itself (`SUB-5`) only when the directory is
                // genuinely empty on disk (no children were discovered), matching the remote arms
                // above. Non-empty folders create `destination_root` via their children, preserve
                // exact child IDs, and allow file/size filters that reject every child to yield an
                // empty `ScanOutcome`.
                if scanned.is_empty() && issues.len() == issues_before {
                    next_id += 1;
                    scanned.push(JobItem {
                        id: next_id,
                        source: entry.path.clone(),
                        destination: destination_root,
                        size: 0,
                        kind: request.kind,
                        state: ItemState::Queued,
                        bytes_transferred: 0,
                        error_code: 0,
                        error_message: String::new(),
                        is_directory: true,
                        verified: false,
                    });
                    progress(next_id);
                }
            } else if path_utils::file_exists(&entry.path) {
                next_id += 1;
                scanned.push(JobItem {
                    id: next_id,
                    source: entry.path.clone(),
                    destination: path_utils::combine_path(
                        normalized_destination,
                        &path_utils::get_file_name(&entry.path),
                    ),
                    size: path_utils::get_file_size(&entry.path),
                    kind: request.kind,
                    state: ItemState::Queued,
                    bytes_transferred: 0,
                    error_code: 0,
                    error_message: String::new(),
                    is_directory: false,
                    verified: false,
                });
                progress(next_id);
            }
        }

        let mut ids = Vec::with_capacity(scanned.len());
        let filter_root = if entry.is_directory {
            entry.path.as_str()
        } else {
            ""
        };
        for item in scanned {
            if request.filter.should_include_relative(&item, filter_root) {
                ids.push(item.id);
                items.push(item);
            }
        }
        entry_ids.push(ids);
    }

    outcome.items = items;
    outcome.entry_ids = entry_ids;
    outcome.issues = issues;
    outcome
}

/// Worker -> UI bridge for one off-thread job build.
struct ScanJobShared {
    mutex: Mutex<ScanJobState>,
    cancel: AtomicBool,
    torn_down: AtomicBool,
    post_target: AtomicUsize,
    progress_posted: AtomicBool,
    thread_id: Mutex<Option<std::thread::ThreadId>>,
}

#[derive(Default)]
struct ScanJobState {
    outcome: Option<ScanOutcome>,
    scanned: u64,
}

impl ScanJobShared {
    fn new(post_target: usize) -> Self {
        Self {
            mutex: Mutex::new(ScanJobState::default()),
            cancel: AtomicBool::new(false),
            torn_down: AtomicBool::new(false),
            post_target: AtomicUsize::new(post_target),
            progress_posted: AtomicBool::new(false),
            thread_id: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ScanJobState> {
        self.mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Posts `message` to the UI thread; false when there is no target (tests) or it is gone.
    fn post(&self, message: u32, wparam: usize) -> bool {
        if self.torn_down.load(Ordering::Acquire) {
            return false;
        }
        let target = self.post_target.load(Ordering::Acquire) as *mut core::ffi::c_void;
        if target.is_null() {
            return false;
        }
        // SAFETY: the target HWND is only published while the window is alive; a destroyed window
        // makes `PostMessageW` fail harmlessly.
        let result = unsafe { PostMessageW(HWND(target), message, WPARAM(wparam), LPARAM(0)) };
        result.is_ok()
    }

    /// Posts `MSG_SCAN_FINISHED` to the UI thread with a short bounded retry if `PostMessageW`
    /// fails transiently while a live target window is attached.
    fn post_finished(&self) -> bool {
        const MAX_ATTEMPTS: usize = 4;
        for attempt in 0..MAX_ATTEMPTS {
            if self.torn_down.load(Ordering::Acquire) {
                return false;
            }
            if self.post_target.load(Ordering::Acquire) == 0 {
                return false;
            }
            if self.post(MSG_SCAN_FINISHED, 0) {
                return true;
            }
            if attempt + 1 < MAX_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        false
    }

    /// Coalesced progress post: at most one message is in flight; the UI clears the flag when it
    /// consumes `MSG_SCAN_PROGRESS`.
    fn post_progress(&self, count: u64) {
        if !self.progress_posted.swap(true, Ordering::AcqRel) && !self.post(MSG_SCAN_PROGRESS, count as usize) {
            self.progress_posted.store(false, Ordering::Release);
        }
    }
}

/// RAII guard for the `ScanWorker` thread: guarantees a completed/error `ScanOutcome` is written
/// before notifying the UI, even if the worker unwinds due to a panic.
struct ScanFinishGuard {
    shared: Arc<ScanJobShared>,
    completed: bool,
}

impl ScanFinishGuard {
    fn new(shared: Arc<ScanJobShared>) -> Self {
        Self {
            shared,
            completed: false,
        }
    }

    fn finish(mut self, outcome: ScanOutcome) {
        {
            let mut state = self.shared.lock();
            state.outcome = Some(outcome);
        }
        self.completed = true;
        let _ = self.shared.post_finished();
    }
}

impl Drop for ScanFinishGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        {
            let mut state = self.shared.lock();
            if state.outcome.is_none() {
                state.outcome = Some(ScanOutcome {
                    cancelled: self.shared.cancel.load(Ordering::Acquire),
                    error: Some(
                        "Listing failed: the scan worker stopped unexpectedly.".to_owned(),
                    ),
                    ..ScanOutcome::default()
                });
            }
        }
        let _ = self.shared.post_finished();
    }
}

/// Reports scan progress to the UI at a bounded rate (the builder calls it per item).
struct ScanReporter {
    shared: Arc<ScanJobShared>,
    last_post: Instant,
}

impl ScanReporter {
    fn report(&mut self, count: u64) {
        {
            let mut state = self.shared.lock();
            state.scanned = count;
        }
        if self.last_post.elapsed() >= Duration::from_millis(80) {
            self.last_post = Instant::now();
            self.shared.post_progress(count);
        }
    }
}

/// Off-thread job builder. Used by the main window and unit-testable without a window: the worker
/// thread stores its outcome in the shared state and (when a window is attached) posts
/// `MSG_SCAN_FINISHED`.
pub struct ScanWorker {
    shared: Arc<ScanJobShared>,
    thread: Option<JoinHandle<()>>,
}

impl ScanWorker {
    /// Starts the worker thread for `request`.
    pub fn start(request: ScanRequest) -> Result<Self, String> {
        Self::start_with_target(request, 0)
    }

    fn start_with_target(request: ScanRequest, post_target: usize) -> Result<Self, String> {
        Self::start_with_fn(post_target, move |cancel, progress| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build_job_items(&request, cancel, progress)
            }))
            .unwrap_or_else(|_| ScanOutcome {
                error: Some("Listing failed: the scan worker stopped unexpectedly.".to_owned()),
                ..ScanOutcome::default()
            })
        })
    }

    fn start_with_fn<F>(post_target: usize, job: F) -> Result<Self, String>
    where
        F: FnOnce(&AtomicBool, &mut dyn FnMut(u64)) -> ScanOutcome + Send + 'static,
    {
        let shared = Arc::new(ScanJobShared::new(post_target));
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("supercopy-scan".to_owned())
            .spawn(move || {
                let guard = ScanFinishGuard::new(Arc::clone(&worker));
                if let Ok(mut id) = worker.thread_id.lock() {
                    *id = Some(std::thread::current().id());
                }
                let mut reporter = ScanReporter {
                    shared: Arc::clone(&worker),
                    last_post: Instant::now(),
                };
                let outcome = job(&worker.cancel, &mut |count| reporter.report(count));
                guard.finish(outcome);
            })
            .map_err(|error| format!("scan: cannot start the listing thread: {error}"))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Publishes the window handle that receives `MSG_SCAN_PROGRESS`/`MSG_SCAN_FINISHED`.
    pub fn set_post_target(&self, target: usize) {
        self.shared.post_target.store(target, Ordering::Release);
    }

    /// Stops posting to the window (window teardown).
    pub fn clear_post_target(&self) {
        self.shared.post_target.store(0, Ordering::Release);
    }

    /// Cancels cooperatively; the worker checks the flag between items and directories.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Release);
    }

    /// Cancels and suppresses every further post (window teardown).
    pub fn set_torn_down(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.torn_down.store(true, Ordering::Release);
        self.shared.post_target.store(0, Ordering::Release);
    }

    /// Items emitted so far (also updated by the progress reporter).
    pub fn scanned_count(&self) -> u64 {
        self.shared.lock().scanned
    }

    /// True when the worker has published a completed outcome in shared state.
    pub fn has_outcome(&self) -> bool {
        self.shared.lock().outcome.is_some()
    }

    /// Takes the completed outcome (the UI calls this from `MSG_SCAN_FINISHED`).
    pub fn take_outcome(&self) -> Option<ScanOutcome> {
        self.shared.lock().outcome.take()
    }

    /// Re-arms the coalesced progress post after the UI consumed `MSG_SCAN_PROGRESS`.
    pub fn note_progress_handled(&self) {
        self.shared.progress_posted.store(false, Ordering::Release);
    }

    /// True when the worker thread has returned.
    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .map(|thread| thread.is_finished())
            .unwrap_or(true)
    }

    /// The worker thread id (evidence that the job build really runs off the UI thread).
    pub fn worker_thread_id(&self) -> Option<std::thread::ThreadId> {
        *self.shared.lock_thread_id()
    }

    /// Joins the worker when it already finished (never blocks the UI thread).
    pub fn join_if_finished(&mut self) {
        if self.is_finished() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

impl ScanJobShared {
    fn lock_thread_id(&self) -> std::sync::MutexGuard<'_, Option<std::thread::ThreadId>> {
        self.thread_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn scan_webdav_tree(
    host: &str,
    port: u16,
    user: Option<&str>,
    pass: Option<&str>,
    path: &str,
    use_ssl: bool,
    kind: JobKind,
    dest_root: &str,
    next_id: &mut u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<JobItem>, String> {
    use crate::core::remote::webdav::WebDavSession;

    let (_, accept_untrusted) = crate::core::remote::site_connect_flags(host, port, user);
    let session = WebDavSession::connect(host, port, use_ssl, user, pass, accept_untrusted, "/", 60)?;

    let auth_prefix = match user {
        Some(u) => format!("{}@", crate::core::remote::percent_encode_userinfo(u)),
        None => String::new(),
    };
    let scheme = if use_ssl { "webdavs" } else { "webdav" };
    let port_part = if (use_ssl && port == 443) || (!use_ssl && port == 80) {
        String::new()
    } else {
        format!(":{}", port)
    };
    let base_prefix = path.trim_end_matches('/').to_owned();
    let _ = base_prefix;

    let mut items = Vec::new();
    let mut queue: Vec<(String, String)> = vec![(path.to_owned(), String::new())];
    let mut guard = 0usize;

    while let Some((remote_dir, local_rel)) = queue.pop() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        guard += 1;
        if guard > 4000 {
            return Err("WebDAV: the remote tree is too deep to enumerate.".to_string());
        }
        let entries = session.list_directory(&remote_dir)?;
        for fentry in entries {
            let remote_child = format!(
                "{}/{}",
                remote_dir.trim_end_matches('/'),
                fentry.name
            );
            let child_rel = if local_rel.is_empty() {
                fentry.name.clone()
            } else {
                format!("{}/{}", local_rel, fentry.name)
            };
            let local_dest = path_utils::combine_path(dest_root, &child_rel.replace('/', "\\"));

            if fentry.is_directory {
                queue.push((remote_child.clone(), child_rel));
                continue;
            }

            *next_id += 1;
            let absolute = if remote_child.starts_with('/') {
                remote_child.clone()
            } else {
                format!("/{}", remote_child)
            };
            items.push(JobItem {
                id: *next_id,
                source: format!("{}://{}{}{}{}", scheme, auth_prefix, host, port_part, absolute),
                destination: local_dest,
                size: fentry.size,
                kind,
                state: ItemState::Queued,
                bytes_transferred: 0,
                error_code: 0,
                error_message: String::new(),
                is_directory: false,
                verified: false,
            });
            progress(*next_id);
        }
    }

    Ok(items)
}

// ---------------------------------------------------------------------------------------------
// SFTP v3 / NFSv3 remote tree scan (the `build_job_items` arms added by t19).
//
// Both protocols expose the same "list one directory -> (name, is_directory, is_symlink, size)"
// shape, so one scanner drives both; only the session and the URL grammar differ. Ordering and
// destination mapping mirror the FTP/WebDAV arms: directories are emitted before their contents,
// ids are allocated in scan order, and the destination is `dest_root\<relative path>` (or a remote
// URL when the destination itself is remote — `path_utils::combine_path` handles both).
// ---------------------------------------------------------------------------------------------

/// One entry of a remote directory listing as the tree scanner needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteScanEntry {
    /// Leaf name exactly as the server returned it (`"."`/`".."` are ignored by the scanner).
    pub name: String,
    /// True for a directory that should be recursed into.
    pub is_directory: bool,
    /// True for a symbolic link (never recursed, even when it points at a directory).
    pub is_symlink: bool,
    /// File size in bytes (`0` when the listing carries no attributes).
    pub size: u64,
}

/// Hard cap on directories visited by one remote tree scan (mirrors the WebDAV decode guard).
pub const MAX_REMOTE_SCAN_DIRECTORIES: usize = 4000;

/// Shared recursive scan for the SFTP v3 / NFSv3 [`build_job_items`] arms.
///
/// `list` enumerates one remote directory and `child_url` builds the transfer URL of one child, so
/// the scanner never knows a protocol's URL grammar. Ordering matches the FTP/WebDAV arms: every
/// directory item is emitted before anything inside it (directories first, depth first), ids are
/// allocated in scan order, filters still apply to the finished list, and cancellation is polled
/// between directories/entries (the caller turns a partial list + the cancel flag into a cancelled
/// outcome).
#[allow(clippy::too_many_arguments)]
pub fn scan_remote_tree<L, U>(
    root_path: &str,
    dest_root: &str,
    kind: JobKind,
    next_id: &mut u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
    mut list: L,
    mut child_url: U,
) -> Result<Vec<JobItem>, String>
where
    L: FnMut(&str) -> Result<Vec<RemoteScanEntry>, String>,
    U: FnMut(&str) -> String,
{
    let mut items = Vec::new();
    let mut queue: Vec<(String, String)> = vec![(root_path.to_owned(), String::new())];
    let mut visited = 0usize;
    while let Some((remote_dir, local_rel)) = queue.pop() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        visited += 1;
        if visited > MAX_REMOTE_SCAN_DIRECTORIES {
            return Err(format!(
                "'{root_path}' contains more than {MAX_REMOTE_SCAN_DIRECTORIES} directories; \
                 refusing to enumerate it (the guard prevents an endless tree)."
            ));
        }
        let mut entries = list(&remote_dir)?;
        entries.retain(|entry| {
            !entry.name.is_empty() && entry.name != "." && entry.name != ".."
        });
        // Directories first: a directory item is always emitted before anything inside it, so the
        // destination folder is known before a file is copied into it.
        let mut child_directories: Vec<(String, String)> = Vec::new();
        for entry in entries
            .iter()
            .filter(|entry| entry.is_directory && !entry.is_symlink)
        {
            let remote_child = remote_child_path(&remote_dir, &entry.name);
            let child_rel = joined_remote_relative(&local_rel, &entry.name);
            *next_id += 1;
            items.push(remote_tree_item(
                *next_id,
                child_url(&remote_child),
                dest_root,
                &child_rel,
                0,
                kind,
                true,
            ));
            progress(*next_id);
            child_directories.push((remote_child, child_rel));
        }
        for entry in entries
            .iter()
            .filter(|entry| !(entry.is_directory && !entry.is_symlink))
        {
            let remote_child = remote_child_path(&remote_dir, &entry.name);
            let child_rel = joined_remote_relative(&local_rel, &entry.name);
            *next_id += 1;
            items.push(remote_tree_item(
                *next_id,
                child_url(&remote_child),
                dest_root,
                &child_rel,
                entry.size,
                kind,
                false,
            ));
            progress(*next_id);
        }
        // Depth-first in listing order: `pop` takes the last pushed, so push reversed.
        for child in child_directories.into_iter().rev() {
            queue.push(child);
        }
    }
    Ok(items)
}

/// One [`JobItem`] of a remote tree scan.
fn remote_tree_item(
    id: u64,
    source: String,
    dest_root: &str,
    relative: &str,
    size: u64,
    kind: JobKind,
    is_directory: bool,
) -> JobItem {
    JobItem {
        id,
        source,
        // Remote listings use `/` separators; local destinations need `\` (combine_path flips
        // them back for a remote destination folder).
        destination: path_utils::combine_path(dest_root, &relative.replace('/', "\\")),
        size,
        kind,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory,
        verified: false,
    }
}

/// Appends one listing name to a remote directory path (raw, like the site manager's
/// `child_remote_path`; remote paths are not local paths and are never normalized).
fn remote_child_path(parent: &str, name: &str) -> String {
    let base = parent.trim_end_matches('/');
    let name = name.trim_start_matches('/');
    if name.is_empty() {
        return if base.is_empty() {
            "/".to_owned()
        } else {
            base.to_owned()
        };
    }
    if base.is_empty() {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// Relative path of one child inside the scanned tree (`""` for the root itself).
fn joined_remote_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Builds the SFTP URL of one tree-scan child.
///
/// Same shape as the site manager (`sftp://[user@]host[:port]/path`, default port 22 omitted). The
/// password deliberately never enters the URL: it lives in the session-only cache and
/// `RemoteEndpoint::parse` resolves it again at transfer time.
pub fn sftp_child_url(host: &str, port: u16, user: Option<&str>, path: &str) -> String {
    let auth = match user.filter(|name| !name.is_empty()) {
        Some(user) => format!("{}@", crate::core::remote::percent_encode_userinfo(user)),
        None => String::new(),
    };
    let port_part = if port == 22 {
        String::new()
    } else {
        format!(":{port}")
    };
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    format!("sftp://{auth}{host}{port_part}{path}")
}

/// Builds the NFSv3 URL of one tree-scan child, preserving the source endpoint's export,
/// explicit ports and AUTH_UNIX ids (a nested export must not be re-derived from the path).
pub fn nfs_child_url(endpoint: &crate::core::remote::RemoteEndpoint, path: &str) -> String {
    let with_path = crate::core::relay::remote_endpoint_with_path(endpoint, path);
    crate::core::relay::remote_endpoint_url(&with_path).unwrap_or_else(|| format!("nfs://{path}"))
}

/// Recursively lists an SFTP v3 directory tree for [`build_job_items`].
///
/// Mirrors the FTP/WebDAV arms: one session for the whole tree, honest connect/listing errors,
/// and the password kept out of every URL.
#[allow(clippy::too_many_arguments)]
fn scan_sftp_tree(
    host: &str,
    port: u16,
    user: Option<&str>,
    pass: Option<&str>,
    path: &str,
    kind: JobKind,
    dest_root: &str,
    next_id: &mut u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<JobItem>, String> {
    let Some(user) = user.filter(|name| !name.is_empty()) else {
        return Err(format!(
            "SFTP connection to {host}:{port} failed: a user name is required"
        ));
    };
    let client = crate::core::remote::SftpClient::new()
        .map_err(|error| format!("SFTP initialization failed: {error}"))?;
    let mut session = client
        .connect(host, port, user, pass)
        .map_err(|error| format!("SFTP connection to {host}:{port} failed: {error}"))?;
    let result = scan_remote_tree(
        path,
        dest_root,
        kind,
        next_id,
        cancel,
        progress,
        |remote_dir| {
            session.list_directory(remote_dir).map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| RemoteScanEntry {
                        name: entry.name,
                        is_directory: entry.is_directory,
                        is_symlink: entry.is_symlink,
                        size: entry.size,
                    })
                    .collect()
            })
        },
        |child| sftp_child_url(host, port, Some(user), child),
    );
    session.disconnect("listing complete");
    result.map_err(|error| format!("SFTP tree scan of '{path}': {error}"))
}

/// Recursively lists an NFSv3 export directory tree for [`build_job_items`].
///
/// The `READDIR` fallback (servers without `READDIRPLUS`) carries no attributes, so every entry of
/// such a listing is reported as a file; `READDIRPLUS` gives real directory markers.
#[allow(clippy::too_many_arguments)]
fn scan_nfs_tree(
    host: &str,
    port: u16,
    mount_port: u16,
    export: &str,
    path: &str,
    uid: u32,
    gid: u32,
    kind: JobKind,
    dest_root: &str,
    next_id: &mut u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<JobItem>, String> {
    let client = crate::core::remote::NfsClient::new()
        .map_err(|error| format!("NFS initialization failed: {error}"))?;
    let mut session = client
        .connect(host, port, mount_port, export, uid, gid)
        .map_err(|error| format!("NFS mount of '{export}' on {host} failed: {error}"))?;
    let endpoint = crate::core::remote::RemoteEndpoint::Nfs3 {
        host: host.to_owned(),
        port,
        mount_port,
        export: export.to_owned(),
        path: path.to_owned(),
        uid,
        gid,
    };
    let result = scan_remote_tree(
        path,
        dest_root,
        kind,
        next_id,
        cancel,
        progress,
        |remote_dir| {
            session.list_directory(remote_dir).map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| RemoteScanEntry {
                        name: entry.name,
                        is_directory: entry.is_directory,
                        // READDIRPLUS attributes are those of the entry itself, so a symlink is
                        // never a recursion target; READDIR has no type information at all.
                        is_symlink: false,
                        size: entry.size,
                    })
                    .collect()
            })
        },
        |child| nfs_child_url(&endpoint, child),
    );
    session.disconnect("listing complete");
    result.map_err(|error| format!("NFS tree scan of '{path}' on {host}: {error}"))
}

/// True for any remote URL that the engine can actually transfer through.
///
/// Every site-manager protocol has a transport in this build: FTP/FTPS, WebDAV/WebDAVS, SFTP v3
/// and NFSv3. SFTP's Pro gate is enforced at connect time, not here — refusing the URL would make
/// a licensed user's saved site unusable. UNC paths (`\\server\share`) deliberately stay on the
/// local path branch: the OS redirector serves them through the ordinary file APIs.
fn is_transferable_remote(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("ftp://")
        || lower.starts_with("ftps://")
        || lower.starts_with("webdav://")
        || lower.starts_with("webdavs://")
        || lower.starts_with("sftp://")
        || lower.starts_with("nfs://")
}

fn matches_filter_item(entry: &SourceEntry, state: ItemState, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    if q == "status:failed" || q == "state:failed" || q == "failed" {
        return state == ItemState::Failed;
    }
    if q == "status:done" || q == "state:done" || q == "done" || q == "completed" {
        return state == ItemState::Done;
    }
    if q == "status:skipped" || q == "state:skipped" || q == "skipped" {
        return state == ItemState::Skipped;
    }
    if q == "status:pending" || q == "state:pending" || q == "pending" {
        return state == ItemState::Pending;
    }

    if let Some(ext) = q.strip_prefix("ext:") {
        let entry_ext = crate::core::path_utils::get_file_extension(&entry.path).to_lowercase();
        let target_ext = if ext.starts_with('.') { ext.to_lowercase() } else { format!(".{}", ext.to_lowercase()) };
        return entry_ext == target_ext;
    }
    if let Some(ext) = q.strip_prefix("*.") {
        let entry_ext = crate::core::path_utils::get_file_extension(&entry.path).to_lowercase();
        return entry_ext == format!(".{}", ext.to_lowercase());
    }

    entry.path.to_lowercase().contains(q)
}

impl MainWindow {

    fn show_from_tray(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        self.tray_hidden = false;
        // SAFETY: the window is live.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = ShowWindow(self.hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.invalidate();
    }

    fn hide_to_tray(&mut self) {
        if self.hwnd.is_invalid() || !self.tray_available {
            return;
        }
        // SAFETY: the window is live.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.tray_hidden = true;
        self.update_tray_text();
        // Tell the user where the window went (Win8/10/11 show this as a toast).
        let _ = self.tray.show_balloon(
            "SuperCopy",
            "SuperCopy is still running in the notification area.",
            false,
        );
    }

    fn update_tray_text(&mut self) {
        if !self.tray_available || self.app_icon.is_invalid() {
            return;
        }
        // SAFETY: GetTickCount64 has no preconditions.
        let now = unsafe { GetTickCount64() };
        if self.running && now - self.last_tray_update_tick < 1000 {
            return; // coalesce the progress stream to <= 1 Hz for Explorer tray IPC safety
        }
        self.last_tray_update_tick = now;

        let mut tooltip = "SuperCopy".to_owned();
        if self.running && self.waiting_for_slot {
            // Queued behind other instances (`maxProcs`): no progress exists yet.
            tooltip.push_str(" - ");
            tooltip.push_str(&crate::ui::i18n::t("ui.state.waiting_slot"));
        } else if self.running {
            let mut fraction = 0.0f64;
            if self.progress.total_bytes > 0 {
                fraction = self.progress.completed_bytes as f64 / self.progress.total_bytes as f64;
            } else if self.progress.total_files > 0 {
                fraction = self.progress.completed_files as f64 / self.progress.total_files as f64;
            }
            let fraction = fraction.clamp(0.0, 1.0);
            let percent = (fraction * 100.0).round() as i32;
            tooltip.push_str(" - ");
            tooltip.push_str(&engine_state_text(self.engine_state));
            tooltip.push_str(" - ");
            tooltip.push_str(&percent.to_string());
            tooltip.push('%');
            let speed_text = self.current_speed_text();
            if !speed_text.is_empty() {
                tooltip.push_str(" - ");
                tooltip.push_str(&speed_text);
            }
            if self.engine.as_ref().map(|e| e.is_paused()).unwrap_or(false) {
                tooltip.push_str(" (paused)");
            }
        } else {
            tooltip.push_str(" - Ready");
        }
        self.tray.update(self.app_icon, &tooltip);
    }

    fn on_tray_message(&mut self, lparam: LPARAM) {
        let event = lparam.0 as u32 & 0xFFFF;
        if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
            self.show_from_tray();
            return;
        }
        if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
            self.hide_tooltip();
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(self.hwnd);
            }
            use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
            let pause_lbl = if self.paused {
                crate::ui::i18n::t("ui.resume")
            } else {
                crate::ui::i18n::t("ui.pause")
            };
            let chosen = FluentMenu::new()
                .item(TrayMenuCommand::Open.as_u32(), "SuperCopy")
                .icon(MenuIcon::Open)
                .separator()
                .item(TrayMenuCommand::PauseResume.as_u32(), pause_lbl)
                .icon(if self.paused { MenuIcon::Play } else { MenuIcon::Pause })
                .enabled(self.running)
                .item(TrayMenuCommand::Cancel.as_u32(), crate::ui::i18n::t("ui.cancel"))
                .icon(MenuIcon::Cancel)
                .danger(true)
                .enabled(self.running)
                .separator()
                .item(TrayMenuCommand::Settings.as_u32(), crate::ui::i18n::t("settings.title"))
                .icon(MenuIcon::Settings)
                .item(TrayMenuCommand::CheckUpdates.as_u32(), crate::ui::i18n::t("menu.help.updates"))
                .icon(MenuIcon::Update)
                .separator()
                .item(TrayMenuCommand::Exit.as_u32(), crate::ui::i18n::t("menu.file.exit"))
                .icon(MenuIcon::Exit)
                .danger(true)
                .show(self.hwnd, pt, self.is_dark(), self.dpi, self.reduced_motion);
            let cmd = match chosen {
                Some(1) => Some(TrayMenuCommand::Open),
                Some(2) => Some(TrayMenuCommand::PauseResume),
                Some(3) => Some(TrayMenuCommand::Cancel),
                Some(4) => Some(TrayMenuCommand::Settings),
                Some(5) => Some(TrayMenuCommand::Exit),
                Some(6) => Some(TrayMenuCommand::CheckUpdates),
                _ => None,
            };
            if let Some(command) = cmd {
                self.on_tray_menu_command(command);
            }
        }
    }

    fn on_tray_menu_command(&mut self, command: TrayMenuCommand) {
        // Tray commands are dispatched from the modal settings loop too; never nest dialogs.
        if self.settings_open {
            return;
        }
        match command {
            TrayMenuCommand::Open => self.show_from_tray(),
            TrayMenuCommand::PauseResume => {
                if self.running {
                    if self.engine.as_ref().map(|e| e.is_paused()).unwrap_or(false) {
                        self.resume_operation();
                    } else {
                        self.pause_operation();
                    }
                }
            }
            TrayMenuCommand::Cancel => self.cancel_operation(),
            TrayMenuCommand::Settings => {
                self.show_from_tray();
                self.open_settings();
            }
            TrayMenuCommand::CheckUpdates => self.check_for_updates(true),
            TrayMenuCommand::Exit => self.exit_application(),
        }
        self.update_tray_text();
    }

    fn on_taskbar_created(&mut self) {
        // Explorer restarted and dropped every notification icon. `re_add` forces a real NIM_ADD.
        self.tray_available = self
            .tray
            .re_add(self.hwnd, self.app_icon, "SuperCopy - Ready");
        if self.tray_available {
            self.update_tray_text();
        } else {
            crate::platform::console::log_event("TRAY", "Tray icon unavailable");
            if self.tray_hidden {
                self.tray_hidden = false;
                self.show_from_tray();
            }
        }
        self.invalidate();
    }

    fn begin_shell_transfer(&mut self) {
        let pending = self.shell_auto_start_pending;
        if !pending || self.running || self.self_test_mode {
            self.shell_auto_start_pending = false;
            if self.unattended && pending && !self.running {
                self.finish_unattended(1, "state=failed reason=the unattended run could not start");
            }
            return;
        }
        if self.entries.is_empty() {
            self.shell_auto_start_pending = false;
            if self.unattended {
                self.finish_unattended(1, "state=failed reason=the job has no source items");
            }
            return;
        }
        // Delete (`--delete`) needs no destination, and SuperPaste already carries `--dest`; only a
        // plain `--sources` transfer has to ask for one. Before this check every verb opened the
        // folder picker, so `--delete` would have silently become a Copy.
        if self.transfer_mode.is_delete() || !trim_copy(&self.destination).is_empty() {
            self.shell_auto_start_pending = false;
            self.start_operation(self.pending_shell_kind);
            if self.unattended && !self.running && !self.scanning && !self.unattended_finished {
                // Validation (or the instance limiter wait) stopped the run synchronously.
                self.finish_unattended(1, "state=failed reason=the transfer did not start");
            }
            return;
        }
        if self.unattended {
            // A scheduled `/job=` run must never open the destination picker.
            self.shell_auto_start_pending = false;
            self.finish_unattended(1, "state=failed reason=the job has no destination folder");
            return;
        }
        if self.browse_destination() {
            self.shell_auto_start_pending = false;
            self.start_operation(self.pending_shell_kind);
        } else {
            // Destination picker cancelled: keep the preloaded list for a manual Copy/Move.
            self.shell_auto_start_pending = false;
        }
    }

    /// Where an update check should go: the licence-gated `/v1/update/check` route when this
    /// machine holds a verified online licence (entitlement + SHA-256), otherwise the public
    /// release feed (check-and-notify only).
    fn update_origin(&self) -> Option<UpdateOrigin> {
        choose_update_origin(
            crate::platform::activation::current_license().is_some(),
            &crate::platform::activation::server_base_url(),
            &self.settings.update_feed_url,
        )
    }

    fn check_for_updates(&mut self, manual: bool) {
        if self.self_test_mode {
            return;
        }
        if self.update_running.load(Ordering::Acquire) {
            if manual {
                self.show_info("An update check is already running.");
            }
            return;
        }
        if let Some(thread) = self.update_thread.take() {
            // Previous worker finished; drain its state before starting a new one.
            let _ = thread.join();
            self.update_job = None;
        }
        let Some(origin) = self.update_origin() else {
            if manual {
                self.show_info(
                    "Activate SuperCopy online (Help > License) or set an update feed URL in Settings > Advanced first.",
                );
            }
            return;
        };

        // Snapshot everything the worker needs. `current_license()` verifies the signature with CNG
        // and decrypts the DPAPI cache, so it stays on the UI thread.
        let licensed = if origin == UpdateOrigin::LicenceServer {
            match crate::platform::activation::current_license() {
                Some(license) => Some((
                    license.license_uuid,
                    crate::platform::activation::device_uuid(),
                    crate::platform::license::get_machine_id(),
                )),
                None => {
                    if manual {
                        self.show_info(
                            "The online licence could not be re-verified, so the licence-server update check was skipped. Activate again from Help > License.",
                        );
                    }
                    return;
                }
            }
        } else {
            None
        };

        self.update_manual = manual;
        let job = Arc::new(UpdateJob {
            mutex: Mutex::new(UpdateJobState {
                phase: UpdatePhase::Check,
                ..Default::default()
            }),
            cancel: UpdaterCancel::new(),
            post_target: AtomicUsize::new(self.hwnd.0 as usize),
        });
        self.update_job = Some(job.clone());
        self.update_running.store(true, Ordering::Release);
        let feed = self.settings.update_feed_url.clone();
        let licence_base = crate::platform::activation::server_base_url();
        let product = crate::platform::activation::PRODUCT_ID;
        let running = self.update_running.clone();
        self.update_thread = Some(std::thread::spawn(move || {
            let current = Updater::get_current_version();
            let result = match (&licensed, origin) {
                (Some((license_uuid, device_uuid, machine_id)), UpdateOrigin::LicenceServer) => {
                    Updater::check_for_update_licensed(
                        &licence_base,
                        product,
                        license_uuid,
                        device_uuid,
                        machine_id,
                        current,
                        "stable",
                        Some(&job.cancel),
                    )
                }
                _ => Updater::check_for_update(&feed, current, Some(&job.cancel)),
            };
            {
                let mut state = job
                    .mutex
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match result {
                    Ok(info) => {
                        state.info = info;
                        state.ok = true;
                    }
                    Err(error) => {
                        state.ok = false;
                        state.error = error;
                    }
                }
                state.done = true;
            }
            let target = job.post_target.load(Ordering::Acquire) as *mut core::ffi::c_void;
            if !target.is_null() {
                // SAFETY: the target HWND is only published while the window is alive.
                let _ =
                    unsafe { PostMessageW(HWND(target), MSG_UPDATE_RESULT, WPARAM(0), LPARAM(0)) };
            }
            running.store(false, Ordering::Release);
        }));
    }

    /// Downloads a licensed update offer to the staging path and SHA-256 verifies it on a worker
    /// thread. Only an explicit manual check reaches this point.
    fn start_update_install(&mut self, info: &UpdateInfo) {
        if self.running {
            self.show_info("Finish or cancel the current operation before installing an update.");
            return;
        }
        if !info.is_installable() {
            self.show_info(
                "This update has no verifiable SHA-256, so SuperCopy will not install it automatically.",
            );
            return;
        }
        if self.update_running.load(Ordering::Acquire) {
            self.show_info("An update task is already running.");
            return;
        }
        if let Some(thread) = self.update_thread.take() {
            let _ = thread.join();
        }
        let staged = Updater::staged_update_path(
            &info.latest_version,
            &std::env::temp_dir().to_string_lossy(),
        );
        self.update_manual = true;
        let job = Arc::new(UpdateJob {
            mutex: Mutex::new(UpdateJobState {
                phase: UpdatePhase::Download,
                info: info.clone(),
                ..Default::default()
            }),
            cancel: UpdaterCancel::new(),
            post_target: AtomicUsize::new(self.hwnd.0 as usize),
        });
        self.update_job = Some(job.clone());
        self.update_running.store(true, Ordering::Release);
        self.result_text = format!("Downloading SuperCopy v{}…", info.latest_version);
        self.invalidate();
        let url = info.asset_url.clone();
        let sha256 = info.sha256.clone();
        let staged_for_worker = staged.clone();
        let running = self.update_running.clone();
        self.update_thread = Some(std::thread::spawn(move || {
            let result =
                Updater::download_and_verify(&url, &sha256, &staged_for_worker, Some(&job.cancel));
            {
                let mut state = job
                    .mutex
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match result {
                    Ok(()) => {
                        state.ok = true;
                        state.staged_path = staged_for_worker;
                    }
                    Err(error) => {
                        state.ok = false;
                        state.error = error;
                    }
                }
                state.done = true;
            }
            let target = job.post_target.load(Ordering::Acquire) as *mut core::ffi::c_void;
            if !target.is_null() {
                // SAFETY: the target HWND is only published while the window is alive.
                let _ =
                    unsafe { PostMessageW(HWND(target), MSG_UPDATE_RESULT, WPARAM(0), LPARAM(0)) };
            }
            running.store(false, Ordering::Release);
        }));
    }

    fn on_update_result(&mut self) {
        let Some(job) = self.update_job.clone() else {
            return;
        };
        let (phase, info, ok, error, staged) = {
            let mut state = job
                .mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !state.done || state.consumed {
                return;
            }
            state.consumed = true;
            (
                state.phase,
                state.info.clone(),
                state.ok,
                state.error.clone(),
                state.staged_path.clone(),
            )
        };
        self.update_running.store(false, Ordering::Release);
        let manual = self.update_manual;

        if phase == UpdatePhase::Download {
            if !ok || staged.is_empty() {
                let message = if error.is_empty() {
                    "The update could not be downloaded.".to_owned()
                } else {
                    error
                };
                self.result_text = "Update download failed".to_owned();
                self.invalidate();
                self.show_info(&message);
                return;
            }
            self.result_text = format!("Update v{} downloaded and verified.", info.latest_version);
            self.invalidate();
            let prompt = format!(
                "SuperCopy v{} was downloaded and its SHA-256 verified.\n\nRestart now to install it?",
                info.latest_version
            );
            let title = crate::ui::i18n::t("ui.app_name");
            if !dialogs::confirm(
                self.hwnd,
                if title.is_empty() { "SuperCopy" } else { &title },
                &prompt,
            ) {
                return;
            }
            let target = match std::env::current_exe() {
                Ok(path) => path.to_string_lossy().into_owned(),
                Err(error) => {
                    self.show_info(&format!("Cannot locate the running executable: {error}"));
                    return;
                }
            };
            match Updater::apply_update(&staged, &target) {
                Ok(script) => {
                    crate::platform::console::log_event(
                        "UPDATE",
                        &format!("verified update staged; self-replace script: {script}"),
                    );
                    self.exit_application();
                }
                Err(error) => self.show_info(&error),
            }
            return;
        }

        // Check phase.
        if !ok {
            if manual && !error.is_empty() {
                self.show_info(&error);
            }
            return;
        }
        if !info.available {
            if manual {
                self.show_info(&format!(
                    "SuperCopy {} is up to date ({}).",
                    Updater::get_current_version(),
                    info.origin.as_str()
                ));
            }
            return;
        }

        let mut text = format!(
            "v{} is available ({}).",
            info.latest_version,
            info.origin.as_str()
        );
        if !info.asset_name.is_empty() {
            text.push('\n');
            text.push_str(&info.asset_name);
        }
        if self.tray_available {
            let _ = self.tray.show_balloon(
                "SuperCopy update",
                &format!("{} is available", info.latest_version),
                false,
            );
        }
        self.result_text = format!("Update available: v{}", info.latest_version);
        self.invalidate();

        if info.is_installable() {
            text.push_str("\n\nThe download is SHA-256 verified before it is installed.");
            if manual {
                let title = crate::ui::i18n::t("ui.app_name");
                if dialogs::confirm(
                    self.hwnd,
                    if title.is_empty() { "SuperCopy" } else { &title },
                    &format!("{text}\n\nDownload and install it now?"),
                ) {
                    self.start_update_install(&info);
                }
            }
        } else {
            // The public release feed publishes no hash, so it stays check-and-notify: no
            // unverified binary is ever executed. Licensed updates carry a SHA-256.
            text.push_str(
                "\n\nThis feed does not publish a SHA-256, so SuperCopy will not install it automatically. Activate online for verified updates, or update manually:",
            );
            if !info.notes_url.is_empty() {
                text.push('\n');
                text.push_str(&info.notes_url);
            }
            if manual {
                self.show_info(&text);
            }
        }
    }

    fn show_close_while_running(&mut self) -> CloseWhileRunning {
        self.hide_tooltip();
        if self.self_test_mode {
            return CloseWhileRunning::CancelAndExit;
        }
        dialogs::show_close_while_running(self.hwnd, self.tray_available)
    }

    fn exit_application(&mut self) {
        self.exit_requested = true;
        if !self.hwnd.is_invalid() {
            // SAFETY: the window is live; WM_CLOSE runs the normal shutdown path.
            let _ = unsafe { SendMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }

    /// `--auto-close`: close the window after a run that finished with zero failures.
    ///
    /// Failed, cancelled, or completed-with-failures runs keep the window open so the result stays
    /// visible. Returns true when the close was requested and the caller must stop touching the
    /// window (WM_CLOSE destroys it synchronously).
    fn maybe_auto_close_after_run(&mut self, state: EngineState) -> bool {
        if !self.cli_auto_close || self.self_test_mode {
            return false;
        }
        if state != EngineState::Completed || self.progress.failed_files > 0 {
            return false;
        }
        // One shot: a later manual run in the same process must not close the window again.
        self.cli_auto_close = false;
        self.exit_application();
        true
    }

    fn on_close(&mut self) {
        self.hide_tooltip();
        if self.closing || self.settings_open {
            return;
        }

        let exit_requested = self.exit_requested;
        self.exit_requested = false;

        if self.running || self.lan_ws.transfer_active {
            // The close-guard dialog must not be parented to a hidden tray window (PH2-7).
            if self.tray_hidden {
                self.show_from_tray();
            }
            self.closing = true;
            let action = if self.self_test_mode || self.unattended {
                // Headless runs never show the close-while-running dialog.
                CloseWhileRunning::CancelAndExit
            } else {
                self.show_close_while_running()
            };
            match action {
                CloseWhileRunning::MinimizeToTray => {
                    self.closing = false;
                    if self.tray_available {
                        self.hide_to_tray();
                    }
                    return;
                }
                CloseWhileRunning::AbortAndExit => {
                    self.closing = false;
                    return;
                }
                CloseWhileRunning::CancelAndExit => {
                    if let Some(cancel) = self.slot_wait_cancel.as_ref() {
                        cancel.store(true, Ordering::Release);
                    }
                    if let Some(worker) = self.scan_worker.as_ref() {
                        worker.cancel();
                    }
                    if let Some(engine) = self.engine.as_ref() {
                        engine.cancel();
                    }
                    if let Some(cancel) = self.wan_share_recv_cancel.take() {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    self.wan_share_sender = None;
                    self.lan_ws.transfer_active = false;
                }
            }
        } else {
            // DESIGN section 11: close-to-tray is optional and must not hijack an explicit Exit.
            if self.settings.close_to_tray
                && self.tray_available
                && !exit_requested
                && !self.self_test_mode
            {
                self.hide_to_tray();
                return;
            }
            self.closing = true;
        }

        self.stop_engine_bounded();
        // SAFETY: the window is live; destroying it runs OnDestroy.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn on_drop_files(&mut self, drop: HDROP) {
        self.hide_tooltip();
        self.empty_drop_hover = false;
        if self.running {
            // SAFETY: releasing the dropped handle is required and safe.
            unsafe {
                DragFinish(drop);
            }
            return;
        }
        let paths = dialogs::take_dropped_paths(drop);
        if self.fluent_sidebar_tab == TAB_LAN_TRANSFER {
            self.lan_ws.drag_over = false;
            self.lan_ws.active_right_tab = crate::ui::renderer::LanRightTab::Send;
            let mut added = Vec::new();
            for p in paths {
                let pb = std::path::PathBuf::from(p);
                if !self.lan_ws.queued_paths.contains(&pb) {
                    self.lan_ws.queued_paths.push(pb.clone());
                }
                added.push(pb);
            }
            if self.lan_peer_drop_page_open && !added.is_empty() {
                if let Some(h) = &self.wan_share_sender {
                    let _ = h.enqueue_batch(added);
                }
                self.lan_peer_drop_page_open = false;
            }
            self.invalidate();
            return;
        }
        let was_empty = self.entries.is_empty();
        self.add_paths(&paths);
        if was_empty
            && !self.entries.is_empty()
            && self.fluent_sidebar_tab == TAB_TRANSFERS
            && !self.composer_open
        {
            self.set_composer_open(true);
        }
    }

    fn on_edit_drop(&mut self, drop: HDROP) {
        if drop.0.is_null() {
            return;
        }
        if self.running {
            // SAFETY: releasing the dropped handle is required and safe.
            unsafe {
                DragFinish(drop);
            }
            return;
        }
        let paths = dialogs::take_dropped_paths(drop);
        for path in paths {
            let normalized = path_utils::normalize_path(&path, false);
            if normalized.is_empty() || !path_utils::directory_exists(&normalized) {
                continue;
            }
            if !self.edit.is_invalid() {
                let wide = to_wide(&normalized);
                // SAFETY: the EDIT and string are live.
                unsafe {
                    let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
            self.destination = normalized;
            self.destination_invalid = false;
            self.invalidate();
            break;
        }
    }

    // ---- Mouse -------------------------------------------------------------------------------

    fn on_left_button_down(&mut self, pixel: POINT) {
        self.hide_tooltip();
        self.compute_layout_internal();
        let dip = self.renderer.pixel_to_dip(pixel);
        if self.fluent_sidebar_tab == TAB_SETTINGS && self.modal_kind == crate::ui::renderer::FluentModalKind::None {
            if dip.y > theme::K_FLUENT_TITLE_BAR_HEIGHT {
                // Commit any open inline edit before processing the new click if clicking elsewhere
                let was_editing = self.d2d_settings.editing_id.is_some();
                if was_editing {
                    self.hide_settings_inline_edit(true);
                }
                let action = self.d2d_settings.on_mouse_down(
                    dip.x,
                    dip.y,
                    &mut self.settings,
                    self.reduced_motion,
                );
                if self.d2d_settings.active_scrub.is_some()
                    || self.d2d_settings.scrollbar_dragging
                    || self.d2d_settings.pressed_id.is_some()
                {
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                self.handle_settings_action(action);
                self.d2d_settings
                    .build_snapshot(self.layout.client, &self.settings);
                self.start_motion(260);
                self.invalidate();
                return;
            }
        }
        if self.modal_kind != crate::ui::renderer::FluentModalKind::None {
            self.on_modal_click(dip.x, dip.y);
            return;
        }
        if self.onboarding_open {
            let spot = if theme::is_empty(self.onboarding_spotlight) {
                self.onboarding_target_rect(self.onboarding_step)
            } else {
                self.onboarding_spotlight
            };
            let (_card, skip_rc, prev_rc, next_rc, dots) =
                Renderer::onboarding_card_rects(self.layout.client, spot);
            if theme::contains(skip_rc, dip.x, dip.y) {
                self.close_onboarding_guide();
                return;
            }
            if self.onboarding_step > 0 && theme::contains(prev_rc, dip.x, dip.y) {
                self.advance_onboarding(-1);
                return;
            }
            if theme::contains(next_rc, dip.x, dip.y) {
                self.advance_onboarding(1);
                return;
            }
            for (idx, dot_rc) in dots.iter().enumerate() {
                if theme::contains(*dot_rc, dip.x, dip.y) {
                    self.onboarding_step = idx;
                    if self.reduced_motion {
                        self.onboarding_spotlight = self.onboarding_target_rect(idx);
                    } else {
                        self.start_motion(320);
                    }
                    self.invalidate();
                    return;
                }
            }
            // Clicking anywhere else advances the tour step (coach-mark convention)
            self.advance_onboarding(1);
            return;
        }
        let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);

        // Mouse input hides the keyboard focus ring; the clicked control becomes the focus target
        // (contract 5.3). Clicking empty background clears any previous focus target (e.g. SearchBox).
        self.focus_visible = false;
        if hit.hit == UiHit::None {
            self.focused = UiHit::None;
        } else if hit.hit != UiHit::List {
            self.focused = hit.hit;
        }
        if hit.hit == UiHit::DestinationField {
            self.focused = UiHit::DestinationField;
            // SAFETY: the EDIT is live.
            unsafe {
                let _ = SetFocus(self.edit);
            }
            self.invalidate();
            return;
        }
        // Avoid bouncing focus to `self.hwnd` when clicking breadcrumb path edit triggers.
        if !matches!(hit.hit, UiHit::BrowserEditPath(_) | UiHit::BrowserCrumbsEmpty(_)) {
            // SAFETY: the window is live.
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }

        if hit.hit == UiHit::BrowserSplitter && self.browser_dual_pane {
            self.browser_splitter_dragging = true;
            self.pressed = UiHit::BrowserSplitter;
            // SAFETY: the window is live.
            unsafe {
                SetCapture(self.hwnd);
            }
            self.invalidate();
            return;
        }

        match hit.hit {
            UiHit::BrowserPaneActivate(p)
            | UiHit::BrowserPaneDrivePicker(p)
            | UiHit::BrowserPaneUp(p)
            | UiHit::BrowserPaneRefresh(p)
            | UiHit::BrowserCrumb(p, _)
            | UiHit::BrowserCrumbsEmpty(p)
            | UiHit::BrowserEditPath(p)
            | UiHit::BrowserFilterClear(p)
            | UiHit::BrowserPaneSelectAll(p)
            | UiHit::BrowserPaneSort(p, _)
            | UiHit::BrowserPaneRowCheck(p, _)
            | UiHit::BrowserPaneRow(p, _) => {
                self.browser_active_pane = p.min(1);
            }
            _ => {}
        }

        let drag_row = match hit.hit {
            UiHit::BrowserPaneRow(pane, idx) => Some((pane.min(1), idx)),
            UiHit::BrowserRow(idx) => Some((self.active_browser_pane(), idx)),
            _ => None,
        };
        if let Some((pane, idx)) = drag_row {
            self.browser_drag = Some(BrowserDragState {
                source_pane: pane,
                anchor_row: idx,
                start_dip: dip,
                current_dip: dip,
                active: false,
                target_pane: None,
                target_sidebar_tab: None,
            });
        }

        self.pressed = hit.hit;
        if self.pressed != UiHit::None {
            // SAFETY: the window is live.
            unsafe {
                SetCapture(self.hwnd);
            }
            if self.pressed == UiHit::RailWorkersMinus {
                self.focused = UiHit::RailWorkersMinus;
                self.set_workers(self.worker_setting - 1);
                unsafe {
                    let _ = SetTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID, 350, None);
                }
            } else if self.pressed == UiHit::RailWorkersPlus {
                self.focused = UiHit::RailWorkersPlus;
                self.set_workers(self.worker_setting + 1);
                unsafe {
                    let _ = SetTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID, 350, None);
                }
            }
        }
        if hit.hit == UiHit::List && hit.row >= 0 {
            self.focused_row = hit.row;
            // SAFETY: GetKeyState has no preconditions.
            let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
            self.select_row(hit.row, control, shift);
        }
        self.invalidate();
    }

    fn on_left_button_up(&mut self, pixel: POINT) {
        if self.browser_splitter_dragging {
            self.browser_splitter_dragging = false;
            self.pressed = UiHit::None;
            // SAFETY: capture is released only when this window owns it.
            unsafe {
                if GetCapture() == self.hwnd {
                    let _ = ReleaseCapture();
                }
            }
            self.update_browser_edits_position();
            self.invalidate();
            return;
        }
        let drag = self.browser_drag.take();
        // Capture the pressed target before ReleaseCapture: releasing sends WM_CAPTURECHANGED,
        // whose handler clears `pressed` synchronously.
        let pressed = self.pressed;
        self.pressed = UiHit::None;
        // SAFETY: capture is released only when this window owns it.
        unsafe {
            let _ = KillTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID);
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
        }
        if let Some(drag_state) = drag {
            if drag_state.active {
                if let Some(target_tab) = drag_state.target_sidebar_tab {
                    let sp = drag_state.source_pane.min(1);
                    let selected = self.selected_entries_in_pane(sp);
                    if target_tab == TAB_TRANSFERS {
                        let sources: Vec<String> = selected
                            .iter()
                            .filter_map(|e| self.pane_transfer_url(sp, &e.path))
                            .collect();
                        if !sources.is_empty() {
                            self.navigate_to(TAB_TRANSFERS);
                            self.set_composer_open(true);
                            self.add_paths(&sources);
                        }
                    } else if target_tab == TAB_LAN_TRANSFER {
                        for e in &selected {
                            if !crate::core::path_utils::is_remote_url(&e.path) {
                                let pb = std::path::PathBuf::from(&e.path);
                                if !self.lan_ws.queued_paths.contains(&pb) {
                                    self.lan_ws.queued_paths.push(pb);
                                }
                            }
                        }
                        self.navigate_to(TAB_LAN_TRANSFER);
                    }
                } else if let Some(target_pane) = drag_state.target_pane {
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    self.browser_transfer_between_panes(drag_state.source_pane, target_pane, shift);
                }
                self.invalidate();
                return;
            }
        }
        if pressed == UiHit::None {
            self.invalidate();
            return;
        }
        let dip = self.renderer.pixel_to_dip(pixel);
        let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);
        if hit.hit == pressed
            && pressed != UiHit::RailWorkersMinus
            && pressed != UiHit::RailWorkersPlus
        {
            self.activate_hit_internal(hit.hit, hit.row, false);
        }
        self.invalidate();
    }

    fn on_right_button_up(&mut self, pixel: POINT) {
        self.hide_tooltip();
        if self.self_test_mode || self.hwnd.is_invalid() {
            return;
        }
        self.compute_layout_internal();
        let dip = self.renderer.pixel_to_dip(pixel);
        let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);
        let mut screen = pixel;
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut screen);
        }

        // Right-click on Browse button or Destination field: choose local folder or FTP destination
        if hit.hit == UiHit::Browse || hit.hit == UiHit::DestinationField {
            if self.running {
                return;
            }
            use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
            if let Some(cmd) = FluentMenu::new()
                .item(MENU_CTX_BROWSE_LOCAL_DEST, crate::ui::i18n::tf("menu.ctx.browse_local_dest"))
                .icon(MenuIcon::AddFolder)
                .item(MENU_CTX_BROWSE_FTP_DEST, crate::ui::i18n::tf("menu.ctx.browse_ftp_dest"))
                .icon(MenuIcon::Globe)
                .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
            {
                match cmd {
                    MENU_CTX_BROWSE_LOCAL_DEST => {
                        let _ = self.browse_destination();
                    }
                    MENU_CTX_BROWSE_FTP_DEST => self.open_ftp_dialog(true),
                    _ => {}
                }
            }
            return;
        }

        if self.fluent_sidebar_tab == TAB_BROWSER
            && !self.composer_open
            && theme::contains(self.layout.content_area, dip.x, dip.y)
        {
            let pane_count = if self.browser_dual_pane { 2 } else { 1 };
            let target_pane = match hit.hit {
                UiHit::BrowserPaneRow(p, _) | UiHit::BrowserPaneRowCheck(p, _) => Some(p.min(1)),
                UiHit::BrowserRow(_) | UiHit::BrowserRowCheck(_) => Some(self.active_browser_pane()),
                _ => (0..pane_count)
                    .find(|&p| theme::contains(self.layout.browser_panes[p].bounds, dip.x, dip.y)),
            };
            if let Some(p) = target_pane {
                self.browser_active_pane = p;
                if let UiHit::BrowserPaneRow(_, idx)
                | UiHit::BrowserPaneRowCheck(_, idx)
                | UiHit::BrowserRow(idx)
                | UiHit::BrowserRowCheck(idx) = hit.hit
                {
                    let st = &mut self.browser_panes[p];
                    if idx < st.entries.len()
                        && !st.selected_set.contains(&idx)
                        && st.selected != idx as i32
                    {
                        Arc::make_mut(&mut st.selected_set).clear();
                        st.selected = idx as i32;
                        st.anchor = Some(idx);
                    }
                    self.focused = UiHit::BrowserPaneRow(p, idx);
                    self.invalidate();
                }
                let st = &self.browser_panes[p];
                let disabled = matches!(
                    &st.source,
                    Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                    if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
                );
                if disabled || st.source.is_none() {
                    return;
                }
                let has_sel = !self.selected_entries_in_pane(p).is_empty();
                let has_path = !st.path.is_empty();
                let has_entries = !st.entries.is_empty();
                let loading = st.loading;
                // Right-click on File Browser column header: reorder columns (Move Left / Right / Reset)
                let pl = &self.layout.browser_panes[p];
                let clicked_col: Option<u8> = if theme::contains(pl.col_name, dip.x, dip.y) {
                    Some(0)
                } else if theme::contains(pl.col_size, dip.x, dip.y) {
                    Some(1)
                } else if !theme::is_empty(pl.col_modified)
                    && theme::contains(pl.col_modified, dip.x, dip.y)
                {
                    Some(2)
                } else {
                    None
                };
                if let Some(col_id) = clicked_col {
                    let pos = self
                        .settings
                        .browser_column_order
                        .iter()
                        .position(|&c| c == col_id)
                        .unwrap_or(0);
                    use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
                    if let Some(cmd) = FluentMenu::new()
                        .item(9101, crate::ui::i18n::tf("browser.col.move_left"))
                        .icon(MenuIcon::MoveLeft)
                        .enabled(pos > 0)
                        .item(9102, crate::ui::i18n::tf("browser.col.move_right"))
                        .icon(MenuIcon::MoveRight)
                        .enabled(pos < 2)
                        .separator()
                        .item(9103, crate::ui::i18n::tf("browser.col.reset"))
                        .icon(MenuIcon::Reset)
                        .enabled(self.settings.browser_column_order != [0, 1, 2])
                        .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
                    {
                        match cmd {
                            9101 if pos > 0 => {
                                self.settings.browser_column_order.swap(pos, pos - 1);
                                if !self.self_test_mode {
                                    let _ = self.settings.save();
                                }
                                self.compute_layout_internal();
                                self.invalidate();
                            }
                            9102 if pos < 2 => {
                                self.settings.browser_column_order.swap(pos, pos + 1);
                                if !self.self_test_mode {
                                    let _ = self.settings.save();
                                }
                                self.compute_layout_internal();
                                self.invalidate();
                            }
                            9103 => {
                                self.settings.browser_column_order = [0, 1, 2];
                                if !self.self_test_mode {
                                    let _ = self.settings.save();
                                }
                                self.compute_layout_internal();
                                self.invalidate();
                            }
                            _ => {}
                        }
                    }
                    return;
                }
                let can_other = self.browser_dual_pane
                    && !self.running
                    && !self.browser_panes[1 - p].path.is_empty()
                    && !matches!(
                        &self.browser_panes[1 - p].source,
                        Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                        if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
                    );
                {
                    use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
                    let is_local_pane = matches!(
                        &self.browser_panes[p].source,
                        Some(crate::ui::mounts::BrowserSource::Local { .. })
                    );
                    let mut menu = FluentMenu::new();
                    if is_local_pane && has_sel {
                        menu = menu
                            .item(MENU_BROWSER_OPEN, crate::ui::i18n::tf("browser.ctx.open"))
                            .icon(MenuIcon::Open)
                            .item(
                                MENU_BROWSER_OPEN_EXPLORER,
                                crate::ui::i18n::tf("browser.ctx.open_explorer"),
                            )
                            .icon(MenuIcon::Explorer)
                            .separator();
                    }
                    menu = menu
                        .item(
                            MENU_BROWSER_ADD_TRANSFER,
                            crate::ui::i18n::tf("browser.ctx.add_transfer"),
                        )
                        .icon(MenuIcon::AddFile)
                        .enabled(has_sel || has_path)
                        .item(
                            MENU_BROWSER_SET_DEST,
                            crate::ui::i18n::tf("browser.ctx.set_dest"),
                        )
                        .icon(MenuIcon::AddFolder)
                        .enabled(has_path);
                    if self.browser_dual_pane {
                        menu = menu
                            .item(
                                MENU_BROWSER_COPY_OTHER,
                                crate::ui::i18n::tf("browser.ctx.copy_other"),
                            )
                            .icon(MenuIcon::Copy)
                            .enabled(has_sel && can_other)
                            .item(
                                MENU_BROWSER_MOVE_OTHER,
                                crate::ui::i18n::tf("browser.ctx.move_other"),
                            )
                            .icon(MenuIcon::MoveRight)
                            .enabled(has_sel && can_other);
                    }
                    menu = menu
                        .separator()
                        .item(
                            MENU_BROWSER_NEW_FOLDER,
                            crate::ui::i18n::tf("browser.ctx.new_folder"),
                        )
                        .icon(MenuIcon::AddFolder)
                        .enabled(has_path)
                        .item(MENU_BROWSER_RENAME, crate::ui::i18n::tf("browser.ctx.rename"))
                        .icon(MenuIcon::Rename)
                        .enabled(has_sel)
                        .item(MENU_BROWSER_DELETE, crate::ui::i18n::tf("browser.ctx.delete"))
                        .icon(MenuIcon::Trash)
                        .danger(true)
                        .enabled(has_sel)
                        .separator()
                        .item(
                            MENU_BROWSER_COPY_PATH,
                            crate::ui::i18n::tf("browser.ctx.copy_path"),
                        )
                        .icon(MenuIcon::Copy)
                        .enabled(has_sel || has_path)
                        .item(MENU_BROWSER_REFRESH, crate::ui::i18n::tf("browser.ctx.refresh"))
                        .icon(MenuIcon::Refresh)
                        .enabled(!loading)
                        .item(
                            MENU_BROWSER_SELECT_ALL,
                            crate::ui::i18n::tf("browser.ctx.select_all"),
                        )
                        .icon(MenuIcon::CheckAll)
                        .enabled(has_entries);

                    let cmd = menu
                        .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
                        .unwrap_or(0);
                    unsafe {
                    match cmd {
                        MENU_BROWSER_OPEN => {
                            let sel_entry = self.selected_entries_in_pane(p).into_iter().next();
                            if let Some(entry) = sel_entry {
                                if entry.is_dir {
                                    self.browser_panes[p].path = entry.path;
                                    self.start_browser_listing_for_pane(p);
                                } else {
                                    let wide = to_wide(&entry.path);
                                    let verb = to_wide("open");
                                    let _ = windows::Win32::UI::Shell::ShellExecuteW(
                                        self.hwnd,
                                        PCWSTR::from_raw(verb.as_ptr()),
                                        PCWSTR::from_raw(wide.as_ptr()),
                                        PCWSTR::null(),
                                        PCWSTR::null(),
                                        SW_SHOWNORMAL,
                                    );
                                }
                            }
                        }
                        MENU_BROWSER_OPEN_EXPLORER => {
                            let sel_entry = self.selected_entries_in_pane(p).into_iter().next();
                            let target = sel_entry
                                .map(|e| e.path)
                                .unwrap_or_else(|| self.browser_panes[p].path.clone());
                            if !target.is_empty() {
                                let _ = crate::platform::shell::reveal_in_explorer(self.hwnd, &target);
                            }
                        }
                        MENU_BROWSER_ADD_TRANSFER => self.browser_add_to_transfer_from_pane(p),
                        MENU_BROWSER_SET_DEST => self.browser_set_as_destination_from_pane(p),
                        MENU_BROWSER_COPY_OTHER => {
                            self.browser_transfer_between_panes(p, 1 - p, false);
                        }
                        MENU_BROWSER_MOVE_OTHER => {
                            self.browser_transfer_between_panes(p, 1 - p, true);
                        }
                        MENU_BROWSER_NEW_FOLDER => self.browser_new_folder(),
                        MENU_BROWSER_RENAME => self.browser_rename_selected(),
                        MENU_BROWSER_DELETE => self.browser_delete_selected(),
                        MENU_BROWSER_COPY_PATH => self.browser_copy_selected_paths(),
                        MENU_BROWSER_REFRESH => self.browser_refresh_pane(p),
                        MENU_BROWSER_SELECT_ALL => {
                            let st = &mut self.browser_panes[p];
                            let len = st.entries.len();
                            let set = Arc::make_mut(&mut st.selected_set);
                            set.clear();
                            for idx in 0..len {
                                set.insert(idx);
                            }
                            self.invalidate();
                        }
                        _ => {}
                    }
                    }
                }
                return;
            }
        }

        // Dedicated History page context menu; never show Transfers queue menu on History/Sites/LAN/Settings
        if !self.composer_open && self.fluent_sidebar_tab == TAB_HISTORY {
            if !self.history_rows.is_empty() {
                let card = self.layout.fluent_empty_zone;
                let row_h = theme::K_FLUENT_QUEUE_ROW_HEIGHT;
                if theme::contains(card, dip.x, dip.y) {
                    let rel_y = dip.y - (card.top + 8.0);
                    if rel_y >= 0.0 {
                        let idx = (rel_y / row_h).floor() as usize;
                        if idx < self.history_rows.len() {
                            self.selected_history_row = idx as i32;
                            self.invalidate();
                        }
                    }
                }
                let row_idx = if self.selected_history_row >= 0
                    && (self.selected_history_row as usize) < self.history_rows.len()
                {
                    self.selected_history_row as usize
                } else {
                    0
                };
                let first = self.history_rows.get(row_idx).cloned();
                let has_local = first
                    .as_ref()
                    .map(|r| !r.target_path.is_empty() || !path_utils::is_remote_url(&r.detail))
                    .unwrap_or(false);
                const MENU_HISTORY_COPY_DEST: u32 = 49104;
                const MENU_HISTORY_REMOVE_SEL: u32 = 49105;
                const MENU_HISTORY_CLEAR_DONE: u32 = 49106;
                const MENU_HISTORY_CLEAR_FAIL: u32 = 49107;
                let has_dest = first
                    .as_ref()
                    .map(|r| !r.target_path.trim().is_empty())
                    .unwrap_or(false);
                use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
                let cmd = FluentMenu::new()
                    .item(MENU_HISTORY_REVEAL, crate::ui::i18n::tf("history.ctx.reveal"))
                    .icon(MenuIcon::Explorer)
                    .enabled(has_local)
                    .item(MENU_HISTORY_COPY_SRC, crate::ui::i18n::tf("history.ctx.copy_src"))
                    .icon(MenuIcon::Copy)
                    .enabled(first.is_some())
                    .item(MENU_HISTORY_COPY_DEST, crate::ui::i18n::tf("history.ctx.copy_dest"))
                    .icon(MenuIcon::Copy)
                    .enabled(has_dest)
                    .separator()
                    .item(MENU_HISTORY_REMOVE_SEL, crate::ui::i18n::tf("history.ctx.remove_selected"))
                    .icon(MenuIcon::Remove)
                    .danger(true)
                    .enabled(first.is_some())
                    .item(MENU_HISTORY_CLEAR_DONE, crate::ui::i18n::tf("history.ctx.clear_completed"))
                    .icon(MenuIcon::Clear)
                    .item(MENU_HISTORY_CLEAR_FAIL, crate::ui::i18n::tf("history.ctx.clear_failed"))
                    .icon(MenuIcon::Clear)
                    .item(MENU_HISTORY_CLEAR, crate::ui::i18n::tf("history.ctx.clear"))
                    .icon(MenuIcon::Trash)
                    .danger(true)
                    .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
                    .unwrap_or(0);
                {
                    {
                        match cmd {
                            MENU_HISTORY_REVEAL => {
                                self.open_history_row_in_explorer(row_idx);
                            }
                            MENU_HISTORY_COPY_SRC => {
                                if let Some(ref r) = first {
                                    copy_text_to_clipboard(self.hwnd, &r.detail);
                                }
                            }
                            MENU_HISTORY_COPY_DEST => {
                                if let Some(ref r) = first {
                                    copy_text_to_clipboard(self.hwnd, &r.target_path);
                                }
                            }
                            MENU_HISTORY_REMOVE_SEL => {
                                // Commit any pending bulk clear before starting a new Remove so
                                // mode=255 never overwrites an uncommitted bulk clear.
                                if self.history_clear_anim_active && self.history_clear_mode != 255 {
                                    let pending_mode = self.history_clear_mode;
                                    self.history_clear_anim_active = false;
                                    self.history_clear_anim_t = 0.0;
                                    self.commit_history_clear(pending_mode);
                                }
                                if row_idx < self.history_rows.len() {
                                    let removed = self.history_rows.remove(row_idx);
                                    save_history_rows(&self.history_rows);
                                    if !self.reduced_motion && !self.self_test_mode {
                                        self.history_removing_rows.push(crate::ui::renderer::RemovingRowAnim {
                                            name: removed.name,
                                            size_text: String::new(),
                                            is_directory: false,
                                            visual_row: row_idx as i32,
                                            t: 0.0,
                                        });
                                        // Also trigger centered broom + sparkles + wind flow sweep!
                                        self.history_clear_mode = 255;
                                        self.history_clear_anim_active = true;
                                        self.history_clear_anim_t = 0.0;
                                        self.start_motion(1200);
                                    }
                                    self.selected_history_row = -1;
                                    self.invalidate();
                                }
                            }
                            MENU_HISTORY_CLEAR_DONE => {
                                self.trigger_history_clear(1);
                            }
                            MENU_HISTORY_CLEAR_FAIL => {
                                self.trigger_history_clear(2);
                            }
                            MENU_HISTORY_CLEAR => {
                                self.trigger_history_clear(0);
                            }
                            _ => {}
                        }
                    }
                }
            }
            return;
        }
        if !self.composer_open && self.fluent_sidebar_tab == TAB_LAN_TRANSFER {
            if !theme::is_empty(self.layout.lan_peers_card)
                && theme::contains(self.layout.lan_peers_card, dip.x, dip.y)
            {
                let sel_peer = usize::try_from(self.lan_ws.selected_peer)
                    .ok()
                    .and_then(|i| self.lan_ws.peers.get(i))
                    .cloned();
                use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
                if let Some(40755) = FluentMenu::new()
                    .item(40755, crate::ui::i18n::tf("menu.ctx.copy_peer_ip"))
                    .icon(MenuIcon::Copy)
                    .enabled(sel_peer.is_some())
                    .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
                {
                    if let Some(p) = sel_peer {
                        copy_text_to_clipboard(self.hwnd, &format!("{}:{}", p.ip, p.tcp_port));
                    }
                }
                return;
            }
            if !self.lan_ws.transfer_active
                && !theme::is_empty(self.layout.lan_send_card)
                && theme::contains(self.layout.lan_send_card, dip.x, dip.y)
            {
                use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
                if let Some(cmd) = FluentMenu::new()
                    .item(40750, crate::ui::i18n::t("menu.file.add_files"))
                    .icon(MenuIcon::AddFile)
                    .item(40751, crate::ui::i18n::t("menu.file.add_folder"))
                    .icon(MenuIcon::AddFolder)
                    .separator()
                    .item(40752, crate::ui::i18n::t("menu.file.clear_list"))
                    .icon(MenuIcon::Clear)
                    .danger(true)
                    .enabled(!self.lan_ws.queued_paths.is_empty())
                    .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
                {
                    match cmd {
                        40750 => {
                            let picked = dialogs::browse_for_files(self.hwnd);
                            for p in picked {
                                let pb = std::path::PathBuf::from(p);
                                if !self.lan_ws.queued_paths.contains(&pb) {
                                    self.lan_ws.queued_paths.push(pb);
                                }
                            }
                            self.invalidate();
                        }
                        40751 => {
                            let picked = dialogs::browse_for_folders(self.hwnd);
                            for p in picked {
                                let pb = std::path::PathBuf::from(p);
                                if !self.lan_ws.queued_paths.contains(&pb) {
                                    self.lan_ws.queued_paths.push(pb);
                                }
                            }
                            self.invalidate();
                        }
                        40752 => {
                            self.lan_ws.queued_paths.clear();
                            self.invalidate();
                        }
                        _ => {}
                    }
                }
            }
            return;
        }
        if !self.composer_open && self.fluent_sidebar_tab != TAB_TRANSFERS {
            return;
        }

        // Right-click inside the file list frame or on a list row
        let in_list = hit.hit == UiHit::List
            || (!theme::is_empty(self.layout.list_frame) && theme::contains(self.layout.list_frame, dip.x, dip.y));
        if in_list {
            if hit.hit == UiHit::List && hit.row >= 0 {
                let actual_index = if self.filter_query.is_empty() {
                    hit.row as usize
                } else {
                    self.filtered_indices.get(hit.row as usize).copied().unwrap_or(usize::MAX)
                };
                if actual_index < self.entries.len() && !self.entries[actual_index].selected {
                    self.select_row(hit.row, false, false);
                }
                self.focused_row = hit.row;
            }
            let any_selected = self.any_selected();
            let has_entries = !self.entries.is_empty();
            let can_edit = !self.running;
            let selected_local = self
                .entries
                .iter()
                .find(|e| e.selected)
                .map(|e| !path_utils::is_remote_url(&e.path))
                .unwrap_or(false);

            use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
            if let Some(cmd_id) = FluentMenu::new()
                .item(MENU_FILE_ADD_FILES, crate::ui::i18n::t("menu.file.add_files"))
                .icon(MenuIcon::AddFile)
                .enabled(can_edit)
                .item(MENU_FILE_ADD_FOLDER, crate::ui::i18n::t("menu.file.add_folder"))
                .icon(MenuIcon::AddFolder)
                .enabled(can_edit)
                .item(MENU_FILE_ADD_FTP, crate::ui::i18n::tf("menu.ctx.add_ftp_src"))
                .icon(MenuIcon::Globe)
                .enabled(can_edit)
                .separator()
                .item(MENU_CTX_OPEN_EXPLORER, crate::ui::i18n::tf("menu.ctx.reveal_explorer"))
                .icon(MenuIcon::Explorer)
                .enabled(any_selected && selected_local)
                .item(MENU_CTX_COPY_PATH, crate::ui::i18n::tf("menu.ctx.copy_path"))
                .icon(MenuIcon::Copy)
                .enabled(has_entries)
                .separator()
                .item(MENU_FILE_REMOVE, crate::ui::i18n::tf("menu.ctx.remove_selected"))
                .icon(MenuIcon::Remove)
                .danger(true)
                .enabled(can_edit && any_selected)
                .item(MENU_FILE_CLEAR, crate::ui::i18n::t("menu.file.clear_list"))
                .icon(MenuIcon::Clear)
                .danger(true)
                .enabled(can_edit && has_entries)
                .show(self.hwnd, screen, self.is_dark(), self.dpi, self.reduced_motion)
            {
                match cmd_id {
                    MENU_CTX_OPEN_EXPLORER => {
                        if let Some(entry) = self.entries.iter().find(|e| e.selected) {
                            let _ = crate::platform::shell::reveal_in_explorer(self.hwnd, &entry.path);
                        }
                    }
                    MENU_CTX_COPY_PATH => {
                        self.copy_selected_paths();
                    }
                    other if other != 0 => {
                        self.on_menu_command(other);
                    }
                    _ => {}
                }
            }
        }
    }

    fn on_stepper_repeat_timer(&mut self) {
        if self.pressed == UiHit::RailWorkersMinus {
            self.set_workers(self.worker_setting - 1);
            unsafe {
                let _ = SetTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID, 50, None);
            }
        } else if self.pressed == UiHit::RailWorkersPlus {
            self.set_workers(self.worker_setting + 1);
            unsafe {
                let _ = SetTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID, 50, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(self.hwnd, STEPPER_REPEAT_TIMER_ID);
            }
        }
    }

    fn on_mouse_move(&mut self, pixel: POINT) {
        let dip = self.renderer.pixel_to_dip(pixel);
        self.cursor_x = dip.x;
        self.cursor_y = dip.y;
        self.cursor_inside = true;
        if self.fluent_sidebar_tab == TAB_SETTINGS
            && self.modal_kind == crate::ui::renderer::FluentModalKind::None
        {
            if !self.d2d_settings.active_scrub.is_some()
                && !self.d2d_settings.scrollbar_dragging
                && dip.y < theme::K_FLUENT_TITLE_BAR_HEIGHT
            {
                if self.d2d_settings.hovered_id.is_some()
                    || self.d2d_settings.hovered_nav.is_some()
                    || self.d2d_settings.scrollbar_hovered
                {
                    self.d2d_settings.hovered_id = None;
                    self.d2d_settings.hovered_nav = None;
                    self.d2d_settings.scrollbar_hovered = false;
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                }
            } else {
                let (changed, action) = self.d2d_settings.on_mouse_move_with_settings(
                    dip.x,
                    dip.y,
                    &mut self.settings,
                );
                if self.d2d_settings.active_scrub.is_some()
                    || self.d2d_settings.is_over_scrubbable_box(dip.x, dip.y)
                {
                    unsafe {
                        if let Ok(cur) =
                            LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_SIZEWE)
                        {
                            SetCursor(cur);
                        }
                    }
                }
                if !matches!(action, crate::ui::settings_view::SettingsAction::None) {
                    self.handle_settings_action(action);
                }
                if changed {
                    self.d2d_settings
                        .build_snapshot(self.layout.client, &self.settings);
                    self.renderer.set_dirty_rect(None);
                    self.invalidate();
                }
                return;
            }
        }
        if self.browser_splitter_dragging && self.browser_dual_pane {
            let left = self.layout.content_area.left;
            let right = self.layout.content_area.right;
            let total = (right - left - 12.0).max(1.0);
            let ratio = ((dip.x - left - 6.0) / total).clamp(0.25, 0.75);
            if (ratio - self.browser_split_ratio).abs() > 0.002 {
                self.browser_split_ratio = ratio;
                self.compute_layout_internal();
                self.update_browser_edits_position();
            }
            self.hovered = UiHit::BrowserSplitter;
            self.invalidate();
            return;
        }
        let next_empty_hover = !self.running
            && self.entries.is_empty()
            && !self.composer_open
            && self.fluent_sidebar_tab == TAB_TRANSFERS
            && !theme::is_empty(self.layout.fluent_empty_zone)
            && theme::contains(self.layout.fluent_empty_zone, dip.x, dip.y);
        let empty_hover_changed = next_empty_hover != self.empty_drop_hover;
        self.empty_drop_hover = next_empty_hover;
        let mut drag_changed = false;
        let mut just_activated: Option<(usize, usize)> = None;
        if let Some(ref mut drag) = self.browser_drag {
            let dx = dip.x - drag.start_dip.x;
            let dy = dip.y - drag.start_dip.y;
            if !drag.active && (dx * dx + dy * dy).sqrt() >= 8.0 {
                drag.active = true;
                drag_changed = true;
                just_activated = Some((drag.source_pane, drag.anchor_row));
            }
            if drag.active {
                drag.current_dip = dip;
                drag.target_sidebar_tab = if theme::contains(self.layout.sidebar_nav_transfers, dip.x, dip.y) {
                    Some(TAB_TRANSFERS)
                } else if theme::contains(self.layout.sidebar_nav_lan, dip.x, dip.y) {
                    Some(TAB_LAN_TRANSFER)
                } else {
                    None
                };
                if drag.target_sidebar_tab.is_none() && self.browser_dual_pane && !self.running {
                    let other = 1 - drag.source_pane;
                    drag.target_pane =
                        theme::contains(self.layout.browser_panes[other].bounds, dip.x, dip.y)
                            .then_some(other);
                } else {
                    drag.target_pane = None;
                }
                drag_changed = true;
            }
        }
        if let Some((sp, row_idx)) = just_activated {
            let st = &mut self.browser_panes[sp];
            if !st.selected_set.contains(&row_idx) {
                Arc::make_mut(&mut st.selected_set).clear();
                st.selected = row_idx as i32;
                st.anchor = Some(row_idx);
            }
        }
        let hit = hit_test_layout(self, &self.layout.clone(), dip.x, dip.y);
        let changed =
            hit.hit != self.hovered || (hit.hit == UiHit::List && hit.row != self.hovered_row);
        self.hovered = hit.hit;
        self.hovered_row = if hit.hit == UiHit::List { hit.row } else { -1 };
        if changed || drag_changed || empty_hover_changed {
            self.renderer.set_dirty_rect(None);
            self.invalidate();
        } else if !self.reduced_motion && self.last_reveal_invalidate.elapsed().as_millis() >= 16 {
            // Pointer-following Fluent Reveal spotlight: invalidate ONLY the hovered control's
            // dirty rect (throttled to >= 16ms / 60 Hz) without full-window redraws.
            let reveal_dip = match hit.hit {
                UiHit::SidebarNavTransfers => Some(self.layout.sidebar_nav_transfers),
                UiHit::SidebarNavHistory => Some(self.layout.sidebar_nav_history),
                UiHit::SidebarSettings => Some(self.layout.sidebar_settings),
                UiHit::SidebarNavSites => Some(self.layout.sidebar_nav_sites),
                UiHit::SidebarNavLan => Some(self.layout.sidebar_nav_lan),
                UiHit::NewTransfer => Some(self.layout.new_transfer_btn),
                _ if !theme::is_empty(self.layout.active_card)
                    && self.fluent_sidebar_tab == TAB_TRANSFERS
                    && !self.composer_open
                    && theme::contains(self.layout.active_card, dip.x, dip.y) =>
                {
                    Some(self.layout.active_card)
                }
                _ => None,
            };
            if let Some(rc) = reveal_dip {
                if !theme::is_empty(rc) && !self.hwnd.is_invalid() {
                    let scale = (self.renderer.dpi().max(96) as f32) / 96.0;
                    let dirty_px = RECT {
                        left: ((rc.left - 2.0) * scale).floor().max(0.0) as i32,
                        top: ((rc.top - 2.0) * scale).floor().max(0.0) as i32,
                        right: ((rc.right + 2.0) * scale).ceil() as i32,
                        bottom: ((rc.bottom + 2.0) * scale).ceil() as i32,
                    };
                    self.last_reveal_invalidate = Instant::now();
                    self.renderer.set_dirty_rect(Some(dirty_px));
                    unsafe {
                        let _ = InvalidateRect(self.hwnd, Some(&dirty_px), BOOL(0));
                    }
                }
            }
        }
        if !self.mouse_tracking {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: the window is live; the tracking struct is initialized.
            self.mouse_tracking = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        self.update_tooltip(pixel);
    }

    fn on_mouse_leave(&mut self) {
        self.hide_tooltip();
        self.mouse_tracking = false;
        let had_cursor = self.cursor_inside;
        self.cursor_inside = false;
        let had_empty = self.empty_drop_hover;
        self.empty_drop_hover = false;
        if had_cursor || had_empty || self.hovered != UiHit::None || self.hovered_row >= 0 {
            self.hovered = UiHit::None;
            self.hovered_row = -1;
            self.renderer.set_dirty_rect(None);
            self.invalidate();
        }
    }

    fn on_mouse_wheel(&mut self, pixel: POINT, wheel_delta: i32) {
        self.hide_tooltip();
        self.compute_layout_internal();
        let dip = self.renderer.pixel_to_dip(pixel);
        let steps = wheel_delta / WHEEL_DELTA_VALUE;
        if steps == 0 {
            return;
        }
        if self.fluent_sidebar_tab == TAB_SETTINGS {
            self.hide_settings_inline_edit(true);
            let (handled_local, action) = self.d2d_settings.on_mouse_wheel_with_settings(
                dip.x,
                dip.y,
                steps,
                &mut self.settings,
            );
            if !matches!(action, crate::ui::settings_view::SettingsAction::None) {
                self.handle_settings_action(action);
            }
            self.d2d_settings
                .build_snapshot(self.layout.client, &self.settings);
            if !handled_local {
                self.start_motion(320);
            }
            self.invalidate();
            return;
        }
        if self.console_open
            && !theme::is_empty(self.layout.console_drawer)
            && theme::contains(self.layout.console_drawer, dip.x, dip.y)
        {
            let max_lines = (theme::height(self.layout.console_drawer_body) / 16.0)
                .floor()
                .max(1.0) as usize;
            let max_scroll = self.console_lines.len().saturating_sub(max_lines);
            let next = (self.console_scroll as isize - (steps as isize) * 3)
                .clamp(0, max_scroll as isize) as usize;
            if next != self.console_scroll {
                self.console_scroll = next;
                self.invalidate();
            }
            return;
        }
        if self.layout.sidebar_visible
            && !theme::is_empty(self.layout.sidebar_devices_viewport)
            && theme::contains(self.layout.sidebar_devices_viewport, dip.x, dip.y)
        {
            let visible_cap = ((theme::height(self.layout.sidebar_devices_viewport) + 3.0) / 43.0)
                .floor()
                .max(1.0) as usize;
            let total = self.fluent_devices().len();
            let max_scroll = total.saturating_sub(visible_cap);
            let next = (self.sidebar_devices_scroll as isize - steps as isize)
                .clamp(0, max_scroll as isize) as usize;
            if next != self.sidebar_devices_scroll {
                self.sidebar_devices_scroll = next;
                self.invalidate();
            }
            return;
        }
        if self.layout.sidebar_visible
            && theme::contains(self.layout.sidebar_devices_region, dip.x, dip.y)
        {
            let visible_slots = self
                .layout
                .sidebar_mount_rows
                .iter()
                .filter(|r| !theme::is_empty(**r))
                .count();
            let max_scroll = self.all_mounts().len().saturating_sub(visible_slots);
            let next = (self.mount_scroll as isize - steps as isize)
                .clamp(0, max_scroll as isize) as usize;
            if next != self.mount_scroll {
                self.mount_scroll = next;
                self.invalidate();
            }
            return;
        }
        if !self.composer_open
            && self.fluent_sidebar_tab == TAB_TRANSFERS
            && !theme::is_empty(self.layout.queue_card)
            && theme::contains(self.layout.queue_card, dip.x, dip.y)
        {
            let total_rows = self.fluent_queue_rows().len();
            let vis = self.layout.queue_rows_visible.max(1) as usize;
            let max_scroll = total_rows.saturating_sub(vis);
            let next = (self.queue_scroll as isize - steps as isize)
                .clamp(0, max_scroll as isize) as usize;
            if next != self.queue_scroll {
                self.queue_scroll = next;
                self.invalidate();
            }
            return;
        }
        if !self.composer_open
            && self.fluent_sidebar_tab == TAB_BROWSER
            && theme::contains(self.layout.content_area, dip.x, dip.y)
        {
            let pane_count = if self.browser_dual_pane { 2 } else { 1 };
            let target_pane = (0..pane_count)
                .find(|&p| theme::contains(self.layout.browser_panes[p].bounds, dip.x, dip.y))
                .unwrap_or_else(|| self.active_browser_pane());
            let vis = self.layout.browser_panes[target_pane].visible_rows.max(1);
            let st = &mut self.browser_panes[target_pane];
            let max_scroll = st.entries.len().saturating_sub(vis);
            if self.reduced_motion {
                let next = (st.scroll as isize - (steps as isize) * 3)
                    .clamp(0, max_scroll as isize) as usize;
                st.scroll_smooth = next as f32;
                st.scroll_target = next as f32;
                if next != st.scroll {
                    st.scroll = next;
                    self.invalidate();
                }
            } else {
                if (st.scroll_target - st.scroll as f32).abs() < 0.01 && (st.scroll_smooth - st.scroll as f32).abs() > 1.0 {
                    st.scroll_smooth = st.scroll as f32;
                    st.scroll_target = st.scroll as f32;
                }
                let next_target = (st.scroll_target - (steps as f32) * 3.0)
                    .clamp(0.0, max_scroll as f32);
                st.scroll_target = next_target;
                self.start_motion(320);
            }
            return;
        }
        // Scroll the composer's legacy form when the cursor is over its sheet, and report the
        // position in the sheet's own coordinates.
        if self.composer_open && theme::contains(self.layout.composer_sheet, dip.x, dip.y) {
            let sheet = self.layout.composer_sheet;
            let dip_x = dip.x - sheet.left;
            let dip_y = dip.y - sheet.top - theme::K_FLUENT_COMPOSER_HEADER_HEIGHT;
            let form = self.composer_layout.clone();
            if !theme::is_empty(form.options_rail) && theme::contains(form.options_rail, dip_x, dip_y)
            {
                let content_bottom = form
                    .rail_transfer
                    .bottom
                    .max(form.rail_options.bottom)
                    .max(form.rail_performance.bottom);
                let max_rail = (content_bottom - form.options_rail.top - theme::height(form.options_rail)).max(0.0);
                if max_rail > 0.0 {
                    if self.reduced_motion {
                        self.scroll_rail_to(self.rail_scroll_offset - steps as f32 * 48.0);
                    } else {
                        self.rail_scroll_target = (self.rail_scroll_target - steps as f32 * 56.0).clamp(0.0, max_rail);
                        self.start_motion(320);
                    }
                    return;
                }
            }
            if !theme::is_empty(form.list_frame) && theme::contains(form.list_frame, dip_x, dip_y) {
                if self.reduced_motion {
                    self.scroll_to(self.scroll_offset - steps * 3);
                } else {
                    let count = if self.running && self.composer_open {
                        self.composer_draft_entries.len() as i32
                    } else {
                        self.entries.len() as i32
                    };
                    let max_scroll = (count - self.layout.visible_rows).max(0) as f32;
                    self.list_scroll_target = (self.list_scroll_target - steps as f32 * 3.0).clamp(0.0, max_scroll);
                    self.start_motion(320);
                }
            }
            return;
        }
        // Compact-mode options rail scrolls by 48 DIP (contract 3.9).
        if !theme::is_empty(self.layout.options_rail)
            && theme::contains(self.layout.options_rail, dip.x, dip.y)
        {
            let content_bottom = self
                .layout
                .rail_transfer
                .bottom
                .max(self.layout.rail_options.bottom)
                .max(self.layout.rail_performance.bottom);
            let content_height = content_bottom - self.layout.options_rail.top;
            let viewport_height = theme::height(self.layout.options_rail);
            let max_rail = (content_height - viewport_height).max(0.0);
            if max_rail > 0.0 {
                if self.reduced_motion {
                    self.scroll_rail_to(self.rail_scroll_offset - steps as f32 * 48.0);
                } else {
                    self.rail_scroll_target = (self.rail_scroll_target - steps as f32 * 56.0).clamp(0.0, max_rail);
                    self.start_motion(320);
                }
                return;
            }
        }
        if !theme::is_empty(self.layout.list_frame)
            && theme::contains(self.layout.list_frame, dip.x, dip.y)
        {
            if self.reduced_motion {
                self.scroll_to(self.scroll_offset - steps * 3);
            } else {
                let max_scroll = (self.entries.len() as i32 - self.layout.visible_rows).max(0) as f32;
                self.list_scroll_target = (self.list_scroll_target - steps as f32 * 3.0).clamp(0.0, max_scroll);
                self.start_motion(320);
            }
        }
    }

    pub fn show_pro_feature_prompt(&mut self, feature_name: &str) -> bool {
        let msg = format!(
            "{} is a SuperCopy Pro feature.\n\nUnlock unlimited multi-threading (up to 16 threads), SFTP/WebDAV cloud sync, automated background scheduling, ReFS block cloning, and NTFS ACL preservation.\n\nWould you like to activate Pro now?",
            feature_name
        );
        let title = "SuperCopy Pro Feature";
        let activate = crate::ui::dialogs::confirm(self.hwnd, title, &msg);
        if activate {
            self.open_license_dialog();
            return self.is_pro();
        }
        false
    }

    fn capture_undo_snapshot(&mut self) {
        if self.undo_stack.len() >= 25 {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(QueueSnapshot {
            entries: self.entries.clone(),
            destination: self.destination.clone(),
        });
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if self.running {
            return;
        }
        if let Some(snapshot) = self.undo_stack.pop() {
            self.redo_stack.push(QueueSnapshot {
                entries: self.entries.clone(),
                destination: self.destination.clone(),
            });
            self.entries = snapshot.entries;
            self.destination = snapshot.destination.clone();
            if !self.edit.is_invalid() {
                let wide = to_wide(&self.destination);
                unsafe {
                    let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
            self.entry_keys.clear();
            for e in &self.entries {
                self.entry_keys.insert(path_key(&e.path));
            }
            self.destination_invalid = false;
            self.destination_error.clear();
            self.recompute_entry_states();
            self.compute_layout_internal();
            self.update_menu_state();
            self.invalidate();
        }
    }

    fn redo(&mut self) {
        if self.running {
            return;
        }
        if let Some(snapshot) = self.redo_stack.pop() {
            self.undo_stack.push(QueueSnapshot {
                entries: self.entries.clone(),
                destination: self.destination.clone(),
            });
            self.entries = snapshot.entries;
            self.destination = snapshot.destination.clone();
            if !self.edit.is_invalid() {
                let wide = to_wide(&self.destination);
                unsafe {
                    let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
            self.entry_keys.clear();
            for e in &self.entries {
                self.entry_keys.insert(path_key(&e.path));
            }
            self.destination_invalid = false;
            self.destination_error.clear();
            self.recompute_entry_states();
            self.compute_layout_internal();
            self.update_menu_state();
            self.invalidate();
        }
    }

    fn copy_selected_paths(&self) {
        let mut selected: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.selected)
            .map(|e| e.path.as_str())
            .collect();
        if selected.is_empty() {
            selected = self.entries.iter().map(|e| e.path.as_str()).collect();
        }
        if !selected.is_empty() {
            let joined = selected.join("\r\n");
            copy_text_to_clipboard(self.hwnd, &joined);
        }
    }

    fn cut_selected_paths(&mut self) {
        if self.running {
            return;
        }
        self.copy_selected_paths();
        self.remove_selected();
    }

    fn paste_from_clipboard(&mut self) {
        if self.running {
            return;
        }
        if let Some(text) = read_text_from_clipboard(self.hwnd) {
            let paths: Vec<String> = text
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !paths.is_empty() {
                self.add_paths(&paths);
            }
        }
    }

    fn select_all_entries(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        for entry in &mut self.entries {
            entry.selected = true;
        }
        self.recompute_entry_states();
        self.invalidate();
    }

    pub fn swap_source_destination(&mut self) {
        if self.running {
            return;
        }
        let old_dest = trim_copy(&self.destination);
        if old_dest.is_empty() && self.entries.is_empty() {
            return;
        }
        self.capture_undo_snapshot();

        let new_dest = if !self.entries.is_empty() {
            if self.entries[0].is_directory {
                self.entries[0].path.clone()
            } else {
                path_utils::get_parent_directory(&self.entries[0].path)
            }
        } else {
            String::new()
        };

        self.destination = new_dest.clone();
        self.destination_invalid = false;
        self.destination_error.clear();
        if !self.edit.is_invalid() {
            let wide = to_wide(&new_dest);
            unsafe {
                let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
            }
        }

        self.entries.clear();
        self.entry_keys.clear();
        if !old_dest.is_empty() {
            self.add_paths(&[old_dest]);
        }

        self.recompute_entry_states();
        self.compute_layout_internal();
        self.update_menu_state();
        self.invalidate();
    }

    fn open_font_dialog(&mut self) {
        if self.fluent_sidebar_tab != TAB_SETTINGS {
            self.settings_return_tab = self.fluent_sidebar_tab;
            self.navigate_to(TAB_SETTINGS);
        }
        if !self.settings_view.is_invalid() {
            SettingsDialog::reveal_setting(
                self.settings_view,
                crate::ui::settings_dialog::PAGE_FONT_TYPOGRAPHY,
                0,
            );
        }
    }

    // ---- Keyboard ----------------------------------------------------------------------------

    fn handle_shortcut(&mut self, key: u32) -> bool {
        // SAFETY: GetKeyState has no preconditions.
        let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
        if !control {
            return false;
        }
        self.focus_visible = true;
        self.invalidate();

        if key == '1' as u32 {
            self.navigate_to(TAB_TRANSFERS);
            return true;
        }
        if key == '2' as u32 {
            self.navigate_to(TAB_HISTORY);
            return true;
        }
        if key == '3' as u32 {
            self.navigate_to(TAB_REMOTE_SITES);
            return true;
        }
        if key == '4' as u32 {
            self.navigate_to(TAB_LAN_TRANSFER);
            return true;
        }
        if key == '5' as u32 {
            self.navigate_to(TAB_BROWSER);
            return true;
        }
        if key == 0xBC /* VK_OEM_COMMA */ {
            self.open_settings();
            return true;
        }
        if key == 'Z' as u32 {
            self.undo();
            return true;
        }
        if key == 'W' as u32 {
            self.swap_source_destination();
            return true;
        }
        if key == 'Y' as u32 {
            self.redo();
            return true;
        }
        if key == 'C' as u32 {
            if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
                self.browser_copy_selected_paths();
            } else {
                self.copy_selected_paths();
            }
            return true;
        }
        if key == 'V' as u32 {
            self.paste_from_clipboard();
            return true;
        }
        if key == 'X' as u32 {
            self.cut_selected_paths();
            return true;
        }
        if key == 'A' as u32 {
            if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
                let p = self.active_browser_pane();
                let st = &mut self.browser_panes[p];
                let len = st.entries.len();
                let set = Arc::make_mut(&mut st.selected_set);
                set.clear();
                for idx in 0..len {
                    set.insert(idx);
                }
                self.invalidate();
            } else {
                self.select_all_entries();
            }
            return true;
        }
        if key == 'N' as u32 {
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
            if shift && self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
                self.browser_new_folder();
                return true;
            }
        }
        if key == '1' as u32 {
            self.navigate_to(TAB_TRANSFERS);
            return true;
        }
        if key == '2' as u32 {
            self.navigate_to(TAB_HISTORY);
            return true;
        }
        if key == '3' as u32 {
            self.navigate_to(TAB_REMOTE_SITES);
            return true;
        }
        if key == '4' as u32 {
            self.navigate_to(TAB_LAN_TRANSFER);
            return true;
        }
        if key == '5' as u32 {
            self.navigate_to(TAB_BROWSER);
            return true;
        }
        if key == 'D' as u32 {
            self.clear_entries();
            return true;
        }
        if key == 'J' as u32 {
            self.open_job_dialog();
            return true;
        }
        if key == 'R' as u32 {
            self.open_ftp_dialog(false);
            return true;
        }
        if key == 'L' as u32 {
            if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
                let p = self.active_browser_pane();
                self.begin_browser_path_edit(p);
            } else {
                self.open_license_dialog();
            }
            return true;
        }
        if key == 'H' as u32 && self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
            self.toggle_show_hidden_files();
            return true;
        }
        if key == 'T' as u32 {
            self.open_font_dialog();
            return true;
        }
        if key == 'O' as u32 {
            if !self.running {
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                if shift {
                    self.add_folder_dialog();
                } else {
                    self.add_files_dialog();
                }
            }
            return true;
        }
        if key == VK_OEM_COMMA_VALUE {
            self.open_settings();
            return true;
        }
        if key == VK_OEM_3_VALUE {
            self.set_console_drawer_open(!self.console_open);
            return true;
        }
        if key == 'F' as u32 {
            if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
                let p = self.active_browser_pane();
                self.open_browser_filter(p);
                return true;
            }
            if self.fluent_sidebar_tab != TAB_SETTINGS
                && !self.composer_open
                && !self.search_edit.is_invalid()
            {
                unsafe {
                    let _ = SetFocus(self.search_edit);
                }
                self.focused = UiHit::SearchBox;
                self.focus_visible = true;
                if !self.search_query.trim().is_empty() {
                    self.refresh_search_hits();
                }
                self.invalidate();
            } else {
                self.prompt_search_filter();
            }
            return true;
        }
        false
    }

    fn on_edit_key_down(&mut self, key: u32) -> bool {
        // Any key input shows the keyboard focus treatment (contract 5.3).
        self.focus_visible = true;
        self.invalidate();
        if key == VK_TAB_VALUE {
            // SAFETY: GetKeyState has no preconditions.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
            self.move_focus(!shift);
            return true;
        }
        if key == VK_ESCAPE_VALUE {
            return true; // Escape never cancels a running copy (contract 5.3)
        }
        self.handle_shortcut(key)
    }

    fn on_edit_focus_changed(&mut self, focused: bool) {
        self.hide_tooltip();
        if focused {
            self.focused = UiHit::DestinationField;
            self.focus_visible = true;
        } else if self.focused == UiHit::DestinationField {
            self.focus_visible = false;
        }
        self.invalidate();
    }

    fn sidebar_hit_for_tab(tab: u8) -> UiHit {
        match tab {
            TAB_HISTORY => UiHit::SidebarNavHistory,
            TAB_BROWSER => UiHit::SidebarDevicePc,
            TAB_REMOTE_SITES => UiHit::SidebarNavSites,
            TAB_LAN_TRANSFER => UiHit::SidebarNavLan,
            TAB_SETTINGS => UiHit::SidebarSettings,
            _ => UiHit::SidebarNavTransfers,
        }
    }

    fn is_sidebar_hit(hit: UiHit) -> bool {
        matches!(
            hit,
            UiHit::SidebarNavTransfers
                | UiHit::SidebarNavHistory
                | UiHit::SidebarDevicePc
                | UiHit::SidebarNavSites
                | UiHit::SidebarNavLan
                | UiHit::SidebarSettings
        )
    }

    fn on_key_down(&mut self, raw_key: u32) {
        self.hide_tooltip();
        if self.modal_kind != crate::ui::renderer::FluentModalKind::None {
            self.on_modal_key_down(raw_key);
            return;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
        let alt = unsafe { GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU.0 as i32) }
            as u16
            & 0x8000
            != 0;

        // Global Ctrl+1..6 direct tab switch across the entire app
        if ctrl && !alt {
            let target_tab = match raw_key {
                0x31 => Some(TAB_TRANSFERS),
                0x32 => Some(TAB_HISTORY),
                0x33 => Some(TAB_BROWSER),
                0x34 => Some(TAB_REMOTE_SITES),
                0x35 => Some(TAB_LAN_TRANSFER),
                0x36 => Some(TAB_SETTINGS),
                _ => None,
            };
            if let Some(tab) = target_tab {
                self.focus_visible = true;
                self.navigate_to(tab);
                unsafe {
                    let _ = SetFocus(self.hwnd);
                }
                return;
            }
            // Global Ctrl+Shift+V pushes local clipboard (text / lossless PNG screenshot) over active v3 share session
            if shift && raw_key == 'V' as u32 {
                self.push_local_clipboard_to_wan_peer(true);
                return;
            }
            // Global Ctrl+K quick-focus top Search / Command box
            if raw_key == 'K' as u32 && !self.search_edit.is_invalid() {
                unsafe {
                    let _ = SetFocus(self.search_edit);
                }
                return;
            }
            // Composer Ctrl+Enter starts transfer immediately
            if raw_key == VK_RETURN_VALUE && self.composer_open && !self.running {
                let kind = if self.mode_index == 1 {
                    JobKind::Move
                } else {
                    JobKind::Copy
                };
                self.start_operation(kind);
                return;
            }
        }

        // Vim-style H/J/K/L directional navigation when not typing in any edit box
        let key = if !ctrl && !alt && !shift && self.d2d_settings.editing_id.is_none() {
            match raw_key {
                0x48 /* H */ => VK_LEFT_VALUE,
                0x4A /* J */ => VK_DOWN_VALUE,
                0x4B /* K */ => VK_UP_VALUE,
                0x4C /* L */ => VK_RIGHT_VALUE,
                _ => raw_key,
            }
        } else {
            raw_key
        };

        if self.fluent_sidebar_tab == TAB_SETTINGS {
            let action = self.d2d_settings.on_key_down(
                key as u16,
                ctrl,
                shift,
                &mut self.settings,
                self.reduced_motion,
            );
            self.handle_settings_action(action);
            self.d2d_settings
                .build_snapshot(self.layout.client, &self.settings);
            self.start_motion(260);
            self.invalidate();
            return;
        }

        // Main Sidebar keyboard zone: Up/Down switches main tabs, Right/Enter enters page content
        if Self::is_sidebar_hit(self.focused) && !self.composer_open {
            let tab_ring = [
                TAB_TRANSFERS,
                TAB_HISTORY,
                TAB_BROWSER,
                TAB_REMOTE_SITES,
                TAB_LAN_TRANSFER,
                TAB_SETTINGS,
            ];
            let cur_i = tab_ring
                .iter()
                .position(|&t| t == self.fluent_sidebar_tab)
                .unwrap_or(0);
            match key {
                VK_UP_VALUE => {
                    let next = tab_ring[(cur_i + tab_ring.len() - 1) % tab_ring.len()];
                    self.focus_visible = true;
                    self.navigate_to(next);
                    self.focused = Self::sidebar_hit_for_tab(next);
                    self.invalidate();
                    return;
                }
                VK_DOWN_VALUE => {
                    let next = tab_ring[(cur_i + 1) % tab_ring.len()];
                    self.focus_visible = true;
                    self.navigate_to(next);
                    self.focused = Self::sidebar_hit_for_tab(next);
                    self.invalidate();
                    return;
                }
                VK_RIGHT_VALUE | VK_RETURN_VALUE | VK_SPACE_VALUE => {
                    self.focus_visible = true;
                    self.focused = UiHit::None;
                    self.move_focus(true);
                    self.invalidate();
                    return;
                }
                _ => {}
            }
        }
        if self.onboarding_open {
            match key {
                VK_ESCAPE_VALUE => self.close_onboarding_guide(),
                VK_LEFT_VALUE => self.advance_onboarding(-1),
                VK_RIGHT_VALUE | VK_RETURN_VALUE | 0x20 /* VK_SPACE */ => self.advance_onboarding(1),
                _ => {}
            }
            return;
        }
        self.focus_visible = true;
        self.invalidate();
        if key == VK_ESCAPE_VALUE && self.composer_open {
            // Escape leaves the composer page; it never cancels a running copy (contract 5.3).
            self.set_composer_open(false);
            return;
        }
        if self.handle_shortcut(key) {
            return;
        }
        if key == VK_TAB_VALUE {
            if self.fluent_sidebar_tab == TAB_BROWSER
                && !self.composer_open
                && self.browser_dual_pane
                && !self.browser_panes.iter().any(|s| s.path_editing || s.filter_open)
            {
                let next_p = 1 - self.active_browser_pane();
                self.browser_active_pane = next_p;
                let st = &self.browser_panes[next_p];
                self.focused = if !st.entries.is_empty() {
                    let row_idx = st.selected.max(0).min(st.entries.len().saturating_sub(1) as i32) as usize;
                    UiHit::BrowserPaneRow(next_p, row_idx)
                } else {
                    UiHit::BrowserPaneDrivePicker(next_p)
                };
                self.invalidate();
                return;
            }
            // SAFETY: GetKeyState has no preconditions.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
            self.move_focus(!shift);
            return;
        }
        if key == VK_ESCAPE_VALUE && self.console_open {
            self.set_console_drawer_open(false);
            return;
        }
        if key == 0x73 /* VK_F4 */ && self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
            let p = self.active_browser_pane();
            self.begin_browser_path_edit(p);
            return;
        }
        if self.fluent_sidebar_tab == TAB_LAN_TRANSFER && !self.composer_open {
            let len = self.lan_ws.peers.len() as i32;
            let action_btns = [
                UiHit::LanSend,
                UiHit::LanShareCode,
                UiHit::LanEnterCode,
                UiHit::LanPickDest,
                UiHit::LanOpenDest,
            ];
            if let Some(pos) = action_btns.iter().position(|&h| h == self.focused) {
                match key {
                    VK_RIGHT_VALUE | VK_DOWN_VALUE => {
                        self.focused = action_btns[(pos + 1) % action_btns.len()];
                        self.invalidate();
                        return;
                    }
                    VK_LEFT_VALUE | VK_UP_VALUE => {
                        if pos > 0 {
                            self.focused = action_btns[pos - 1];
                        } else if len > 0 {
                            let idx = self.lan_ws.selected_peer.clamp(0, len - 1) as usize;
                            self.focused = UiHit::LanSelectPeer(idx);
                        } else {
                            self.focused = Self::sidebar_hit_for_tab(TAB_LAN_TRANSFER);
                        }
                        self.invalidate();
                        return;
                    }
                    VK_RETURN_VALUE | VK_SPACE_VALUE => {
                        self.activate_hit_internal(self.focused, -1, true);
                        return;
                    }
                    _ => {}
                }
            }
            match key {
                VK_LEFT_VALUE => {
                    self.focused = Self::sidebar_hit_for_tab(TAB_LAN_TRANSFER);
                    self.invalidate();
                    return;
                }
                VK_RIGHT_VALUE => {
                    self.focused = UiHit::LanSend;
                    self.invalidate();
                    return;
                }
                VK_UP_VALUE if len > 0 => {
                    self.lan_ws.selected_peer = (self.lan_ws.selected_peer - 1).clamp(0, len - 1);
                    self.focused = UiHit::LanSelectPeer(self.lan_ws.selected_peer as usize);
                    self.invalidate();
                    return;
                }
                VK_DOWN_VALUE if len > 0 => {
                    self.lan_ws.selected_peer = (self.lan_ws.selected_peer + 1).clamp(0, len - 1);
                    self.focused = UiHit::LanSelectPeer(self.lan_ws.selected_peer as usize);
                    self.invalidate();
                    return;
                }
                VK_SPACE_VALUE | VK_RETURN_VALUE if len > 0 => {
                    let idx = self.lan_ws.selected_peer.clamp(0, len - 1) as usize;
                    self.activate_hit_internal(UiHit::LanSelectPeer(idx), -1, true);
                    return;
                }
                _ => {}
            }
        }
        if self.fluent_sidebar_tab == TAB_REMOTE_SITES && !self.composer_open {
            let len = self.saved_mounts_cache.len() as i32;
            let action_btns = [
                UiHit::SiteNew,
                UiHit::SiteTest,
                UiHit::SiteSave,
                UiHit::SiteDelete,
            ];
            if let Some(pos) = action_btns.iter().position(|&h| h == self.focused) {
                match key {
                    VK_RIGHT_VALUE | VK_DOWN_VALUE => {
                        self.focused = action_btns[(pos + 1) % action_btns.len()];
                        self.invalidate();
                        return;
                    }
                    VK_LEFT_VALUE | VK_UP_VALUE => {
                        if pos > 0 {
                            self.focused = action_btns[pos - 1];
                        } else if len > 0 {
                            let idx = self.site_ws.selected_idx.clamp(0, len - 1) as usize;
                            self.focused = UiHit::SiteSelect(idx);
                        } else {
                            self.focused = Self::sidebar_hit_for_tab(TAB_REMOTE_SITES);
                        }
                        self.invalidate();
                        return;
                    }
                    VK_RETURN_VALUE | VK_SPACE_VALUE => {
                        self.activate_hit_internal(self.focused, -1, true);
                        return;
                    }
                    _ => {}
                }
            }
            match key {
                VK_LEFT_VALUE => {
                    self.focused = Self::sidebar_hit_for_tab(TAB_REMOTE_SITES);
                    self.invalidate();
                    return;
                }
                VK_RIGHT_VALUE => {
                    self.focused = UiHit::SiteNew;
                    self.invalidate();
                    return;
                }
                VK_UP_VALUE if len > 0 => {
                    let cur = self.site_ws.selected_idx.max(0);
                    let next = (cur - 1).clamp(0, len - 1) as usize;
                    self.focused = UiHit::SiteSelect(next);
                    self.activate_hit_internal(UiHit::SiteSelect(next), -1, true);
                    return;
                }
                VK_DOWN_VALUE if len > 0 => {
                    let cur = self.site_ws.selected_idx.max(0);
                    let next = (cur + 1).clamp(0, len - 1) as usize;
                    self.focused = UiHit::SiteSelect(next);
                    self.activate_hit_internal(UiHit::SiteSelect(next), -1, true);
                    return;
                }
                VK_RETURN_VALUE | VK_SPACE_VALUE if len > 0 => {
                    let idx = self.site_ws.selected_idx.clamp(0, len - 1) as usize;
                    self.activate_hit_internal(UiHit::SiteSelect(idx), -1, true);
                    return;
                }
                _ => {}
            }
        }
        if self.fluent_sidebar_tab == TAB_HISTORY && !self.composer_open {
            if key == VK_LEFT_VALUE {
                self.focused = Self::sidebar_hit_for_tab(TAB_HISTORY);
                self.invalidate();
                return;
            }
            let len = self.history_rows.len() as i32;
            if len > 0 {
                match key {
                    VK_UP_VALUE => {
                        self.selected_history_row = (self.selected_history_row - 1).clamp(0, len - 1);
                        self.focused = UiHit::HistoryRow(self.selected_history_row as usize);
                        self.invalidate();
                        return;
                    }
                    VK_DOWN_VALUE => {
                        self.selected_history_row = (self.selected_history_row + 1).clamp(0, len - 1);
                        self.focused = UiHit::HistoryRow(self.selected_history_row as usize);
                        self.invalidate();
                        return;
                    }
                    VK_HOME_VALUE => {
                        self.selected_history_row = 0;
                        self.focused = UiHit::HistoryRow(0);
                        self.invalidate();
                        return;
                    }
                    VK_END_VALUE => {
                        self.selected_history_row = len - 1;
                        self.focused = UiHit::HistoryRow((len - 1) as usize);
                        self.invalidate();
                        return;
                    }
                    VK_RETURN_VALUE | VK_SPACE_VALUE => {
                        let idx = self.selected_history_row.clamp(0, len - 1) as usize;
                        self.open_history_row_in_explorer(idx);
                        return;
                    }
                    _ => {}
                }
            }
        }
        if self.fluent_sidebar_tab == TAB_TRANSFERS && !self.composer_open {
            if key == 0x20 /* VK_SPACE */ && self.running && self.focused == UiHit::None {
                if self.paused {
                    self.resume_operation();
                } else {
                    self.pause_operation();
                }
                return;
            }
            if key == 'G' as u32 && !self.entries.is_empty() {
                self.active_graph_expanded = !self.active_graph_expanded;
                self.compute_layout_internal();
                self.invalidate();
                return;
            }
            if self.focused != UiHit::List {
                match key {
                    VK_RIGHT_VALUE | VK_DOWN_VALUE => {
                        self.move_focus(true);
                        return;
                    }
                    VK_LEFT_VALUE => {
                        let mut order = [UiHit::None; FOCUS_ORDER_CAPACITY];
                        let count = self.build_focus_order(&mut order);
                        let idx = focus_index(&order[..count], self.focused);
                        if idx <= 0 {
                            self.focused = Self::sidebar_hit_for_tab(TAB_TRANSFERS);
                            self.invalidate();
                        } else {
                            self.move_focus(false);
                        }
                        return;
                    }
                    VK_UP_VALUE => {
                        self.move_focus(false);
                        return;
                    }
                    VK_RETURN_VALUE | VK_SPACE_VALUE if self.focused != UiHit::None => {
                        self.activate_hit_internal(self.focused, self.focused_row, true);
                        return;
                    }
                    _ => {}
                }
            }
        }
        if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
            let p = self.active_browser_pane();
            if key == VK_LEFT_VALUE {
                if self.browser_dual_pane && p == 1 {
                    self.browser_active_pane = 0;
                    self.invalidate();
                } else if self.pane_can_go_up(p) {
                    self.browser_go_up_for_pane(p);
                } else {
                    self.focused = Self::sidebar_hit_for_tab(TAB_BROWSER);
                    self.invalidate();
                }
                return;
            }
            if key == VK_RIGHT_VALUE {
                let sel = self.browser_panes[p].selected;
                if sel >= 0 && (sel as usize) < self.browser_panes[p].entries.len() {
                    if self.browser_panes[p].entries[sel as usize].is_dir {
                        self.browser_activate_row_in_pane(p, sel as usize);
                        return;
                    }
                }
                if self.browser_dual_pane && p == 0 {
                    self.browser_active_pane = 1;
                    self.invalidate();
                }
                return;
            }
            if key == VK_ESCAPE_VALUE {
                if self.browser_panes.iter().any(|s| s.path_editing) {
                    self.cancel_browser_path_edit();
                } else if self.browser_panes[p].filter_open {
                    self.close_browser_filter(p);
                }
                return;
            }
            if key == VK_F2_VALUE {
                self.browser_rename_selected();
                return;
            }
            if key == VK_DELETE_VALUE {
                self.browser_delete_selected();
                return;
            }
            if key == 0x74 /* VK_F5 */ {
                self.browser_refresh_pane(p);
                return;
            }
            if key == 0x75 /* VK_F6 */ && self.browser_dual_pane {
                self.browser_active_pane = 1 - p;
                self.invalidate();
                return;
            }
            if key == 0x08 /* VK_BACK */ {
                if self.pane_can_go_up(p) {
                    self.browser_go_up_for_pane(p);
                }
                return;
            }
            if key == VK_RETURN_VALUE {
                let sel = self.browser_panes[p].selected;
                if sel >= 0 && (sel as usize) < self.browser_panes[p].entries.len() {
                    self.browser_activate_row_in_pane(p, sel as usize);
                    return;
                }
            }
            if key == 0x20 /* VK_SPACE */ {
                let sel = self.browser_panes[p].selected;
                if sel >= 0 && (sel as usize) < self.browser_panes[p].entries.len() {
                    let idx = sel as usize;
                    let set = Arc::make_mut(&mut self.browser_panes[p].selected_set);
                    if !set.insert(idx) {
                        set.remove(&idx);
                    }
                    self.invalidate();
                    return;
                }
            }
            if matches!(
                key,
                VK_UP_VALUE
                    | VK_DOWN_VALUE
                    | VK_HOME_VALUE
                    | VK_END_VALUE
                    | VK_PRIOR_VALUE
                    | VK_NEXT_VALUE
            ) {
                let len = self.browser_panes[p].entries.len() as i32;
                if len > 0 {
                    let vis = self.layout.browser_panes[p].visible_rows.max(1);
                    let page = vis as i32;
                    let cur = if self.browser_panes[p].selected < 0 {
                        0
                    } else {
                        self.browser_panes[p].selected
                    };
                    let next = match key {
                        VK_UP_VALUE => (cur - 1).max(0),
                        VK_DOWN_VALUE => (cur + 1).min(len - 1),
                        VK_HOME_VALUE => 0,
                        VK_END_VALUE => len - 1,
                        VK_PRIOR_VALUE => (cur - page).max(0),
                        VK_NEXT_VALUE => (cur + page).min(len - 1),
                        _ => cur,
                    };
                    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                    let st = &mut self.browser_panes[p];
                    let next_u = next as usize;
                    if shift {
                        let anchor = st.anchor.unwrap_or(cur.max(0) as usize);
                        st.anchor = Some(anchor);
                        let set = Arc::make_mut(&mut st.selected_set);
                        set.clear();
                        let lo = anchor.min(next_u);
                        let hi = anchor.max(next_u);
                        for idx in lo..=hi {
                            set.insert(idx);
                        }
                    } else {
                        st.anchor = Some(next_u);
                        let set = Arc::make_mut(&mut st.selected_set);
                        set.clear();
                        set.insert(next_u);
                    }
                    st.selected = next;
                    if next_u < st.scroll {
                        st.scroll = next_u;
                    } else if next_u >= st.scroll + vis {
                        st.scroll = next_u + 1 - vis;
                    }
                    self.focused = UiHit::BrowserPaneRow(p, next_u);
                    self.invalidate();
                }
                return;
            }
        }
        if key == 0x74 /* VK_F5 */ {
            if !self.running {
                self.mode_index = 0;
                self.start_operation(JobKind::Copy);
            }
            return;
        }
        if key == 0x75 /* VK_F6 */ {
            if !self.running {
                self.mode_index = 1;
                self.start_operation(JobKind::Move);
            }
            return;
        }
        if key == 0x70 /* VK_F1 */ {
            self.show_about();
            return;
        }
        if key == 0x79 /* VK_F10 */ {
            // Keyboard path to the application menu: the old menu bar's Alt mnemonics still work
            // inside the native popup once it is open.
            self.open_app_menu();
            return;
        }
        if key == 0x20 /* VK_SPACE */ && self.running {
            if self.paused {
                self.resume_operation();
            } else {
                self.pause_operation();
            }
            return;
        }
        if key == VK_ESCAPE_VALUE {
            if !self.filter_query.is_empty() {
                self.clear_search_filter();
            }
            return; // never cancels a running copy (contract 5.3)
        }
        if key == VK_DELETE_VALUE {
            self.remove_selected();
            return;
        }
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
        if self.focused == UiHit::List {
            if self.entries.is_empty() {
                return;
            }
            let last = self.entries.len() as i32 - 1;
            let mut current = self.focused_row;
            if current < 0 || current > last {
                current = 0;
                for (index, entry) in self.entries.iter().enumerate() {
                    if entry.selected {
                        current = index as i32;
                        break;
                    }
                }
            }
            let page = self.layout.visible_rows.max(1);
            let target = match key {
                VK_UP_VALUE => (current - 1).max(0),
                VK_DOWN_VALUE => (current + 1).min(last),
                VK_HOME_VALUE => 0,
                VK_END_VALUE => last,
                VK_PRIOR_VALUE => (current - page).max(0),
                VK_NEXT_VALUE => (current + page).min(last),
                _ => return,
            };
            self.move_list_focus(target, shift);
            return;
        }
        if self.focused == UiHit::RailModeCopy || self.focused == UiHit::RailModeMove {
            if self.running {
                return;
            }
            match key {
                VK_LEFT_VALUE | VK_HOME_VALUE => {
                    self.activate_hit_internal(UiHit::RailModeCopy, -1, true)
                }
                VK_RIGHT_VALUE | VK_END_VALUE => {
                    self.activate_hit_internal(UiHit::RailModeMove, -1, true)
                }
                VK_SPACE_VALUE => self.activate_hit_internal(
                    if self.mode_index == 1 {
                        UiHit::RailModeMove
                    } else {
                        UiHit::RailModeCopy
                    },
                    -1,
                    true,
                ),
                _ => {}
            }
            return;
        }
        if self.focused == UiHit::RailPolicyOverwrite
            || self.focused == UiHit::RailPolicySkip
            || self.focused == UiHit::RailPolicyRename
        {
            if self.running {
                return;
            }
            let mut index = self.policy_index.clamp(0, 2);
            match key {
                VK_LEFT_VALUE | VK_DOWN_VALUE => index = (index + 2) % 3,
                VK_RIGHT_VALUE | VK_UP_VALUE => index = (index + 1) % 3,
                VK_HOME_VALUE => index = 0,
                VK_END_VALUE => index = 2,
                VK_SPACE_VALUE => {}
                _ => return,
            }
            let target_hit = match index {
                0 => UiHit::RailPolicyOverwrite,
                1 => UiHit::RailPolicySkip,
                _ => UiHit::RailPolicyRename,
            };
            self.activate_hit_internal(target_hit, -1, true);
            return;
        }
        if self.focused == UiHit::RailWorkersMinus || self.focused == UiHit::RailWorkersPlus {
            if self.running {
                return;
            }
            match key {
                VK_UP_VALUE | VK_RIGHT_VALUE => self.set_workers(self.worker_setting + 1),
                VK_DOWN_VALUE | VK_LEFT_VALUE => self.set_workers(self.worker_setting - 1),
                VK_HOME_VALUE => self.set_workers(0),
                VK_END_VALUE => self.set_workers(theme::K_STEPPER_MAX as i32),
                VK_PRIOR_VALUE => self.set_workers(self.worker_setting + 8),
                VK_NEXT_VALUE => self.set_workers(self.worker_setting - 8),
                _ => {}
            }
            return;
        }
        if key == VK_SPACE_VALUE || key == VK_RETURN_VALUE {
            if self.focused == UiHit::SourceField {
                if key == VK_RETURN_VALUE && !self.running {
                    self.add_files_dialog();
                }
                return;
            }
            if self.focused == UiHit::DestinationField {
                return; // Enter in an EDIT never starts a copy (contract 5.3)
            }
            self.activate_hit_internal(self.focused, self.focused_row, true);
        }
    }

    fn on_command(&mut self, id: i32, notification: u16) {
        if id == EDIT_CONTROL_ID && notification as u32 == EN_CHANGE {
            self.read_edit_destination();
            return;
        }
        if id == FILTER_EDIT_CONTROL_ID && notification as u32 == EN_CHANGE {
            self.sync_browser_filter_from_edit();
            return;
        }
        if id == SITE_PORT_EDIT_ID && notification as u32 == EN_CHANGE {
            if !self.site_ws.suppress_port_track {
                self.site_ws.port_manually_edited = true;
            }
            return;
        }
        self.on_menu_command(id as u32);
    }

    // ---- Menu --------------------------------------------------------------------------------

    fn create_menu_bar(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        // Native popups follow the app's preferred menu mode; the Fluent shell is dark.
        apply_dark_menu_mode(self.is_dark());
        // SAFETY: menu creation has no preconditions; the handles are owned by this window.
        let menus = unsafe {
            (
                CreateMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
                CreatePopupMenu(),
            )
        };
        let (Ok(bar), Ok(app_menu), Ok(file_menu), Ok(job_menu), Ok(mode_menu), Ok(tools_menu), Ok(theme_menu), Ok(help_menu), Ok(language_menu)) = menus else {
            // Destroy any menus that succeeded so partial allocation failure never leaks HMENUs.
            for maybe in [menus.0, menus.1, menus.2, menus.3, menus.4, menus.5, menus.6, menus.7, menus.8] {
                if let Ok(m) = maybe {
                    unsafe {
                        let _ = DestroyMenu(m);
                    }
                }
            }
            return;
        };

        // Theme submenu
        for (id, text) in [
            (MENU_THEME_SYSTEM, crate::ui::i18n::t("menu.option.theme.system")),
            (MENU_THEME_LIGHT, crate::ui::i18n::t("menu.option.theme.light")),
            (MENU_THEME_DARK, crate::ui::i18n::t("menu.option.theme.dark")),
        ] {
            let wide = to_wide(text);
            unsafe {
                let _ = AppendMenuW(theme_menu, MF_STRING, id as usize, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
        let cur_theme_idx = match self.theme_mode {
            ThemeMode::System => 0,
            ThemeMode::Light => 1,
            ThemeMode::Dark => 2,
        };
        unsafe {
            let _ = CheckMenuRadioItem(
                theme_menu,
                MENU_THEME_SYSTEM,
                MENU_THEME_DARK,
                MENU_THEME_SYSTEM + cur_theme_idx,
                MF_BYCOMMAND.0,
            );
        }

        // Language submenu
        for (idx, lang) in crate::ui::i18n::Language::ALL.iter().enumerate() {
            let wide = to_wide(lang.display_name());
            let id = MENU_LANG_BASE + idx as u32;
            unsafe {
                let _ = AppendMenuW(language_menu, MF_STRING, id as usize, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
        let cur_lang_idx = match crate::ui::i18n::current_language() {
            crate::ui::i18n::Language::English => 0,
            crate::ui::i18n::Language::TraditionalChineseTw => 1,
            crate::ui::i18n::Language::TraditionalChineseHk => 2,
            crate::ui::i18n::Language::SimplifiedChinese => 3,
            crate::ui::i18n::Language::Japanese => 4,
            crate::ui::i18n::Language::German => 5,
        };
        unsafe {
            let _ = CheckMenuRadioItem(
                language_menu,
                MENU_LANG_BASE,
                MENU_LANG_BASE + 5,
                MENU_LANG_BASE + cur_lang_idx,
                MF_BYCOMMAND.0,
            );
        }

        // JobMng menu
        for (id, text) in [
            (MENU_JOBMNG_MANAGE, crate::ui::i18n::t("menu.jobmng.manage")),
            (MENU_JOBMNG_SCHEDULER, crate::ui::i18n::t("menu.jobmng.scheduler")),
        ] {
            let wide = to_wide(text);
            unsafe {
                let _ = AppendMenuW(job_menu, MF_STRING, id as usize, PCWSTR::from_raw(wide.as_ptr()));
            }
        }

        // Mode menu
        for (idx, _mode) in crate::core::types::TransferMode::ALL.iter().enumerate() {
            let mode_key = match idx {
                0 => "mode.diff_no_overwrite",
                1 => "mode.diff_size_date",
                2 => "mode.diff_newer",
                3 => "mode.copy_overwrite",
                4 => "mode.exist_size_date",
                5 => "mode.exist_newer",
                6 => "mode.sync_size_date",
                7 => "mode.sync_newer",
                8 => "mode.move_overwrite",
                9 => "mode.move_no_overwrite",
                10 => "mode.delete_all",
                _ => "mode.verify",
            };
            let wide = to_wide(crate::ui::i18n::t(mode_key));
            let id = MENU_MODE_BASE + idx as u32;
            unsafe {
                let _ = AppendMenuW(mode_menu, MF_STRING, id as usize, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
        let cur_mode_idx = crate::core::types::TransferMode::ALL
            .iter()
            .position(|&m| m == self.transfer_mode)
            .unwrap_or(1) as u32;
        unsafe {
            let _ = CheckMenuRadioItem(
                mode_menu,
                MENU_MODE_BASE,
                MENU_MODE_BASE + 11,
                MENU_MODE_BASE + cur_mode_idx,
                MF_BYCOMMAND.0,
            );
        }

        for (menu, flags, id, text) in [
            (
                file_menu,
                MF_STRING,
                MENU_FILE_ADD_FILES,
                crate::ui::i18n::t("menu.file.add_files"),
            ),
            (
                file_menu,
                MF_STRING,
                MENU_FILE_ADD_FOLDER,
                crate::ui::i18n::t("menu.file.add_folder"),
            ),
            (
                file_menu,
                MF_STRING,
                MENU_FILE_ADD_FTP,
                crate::ui::i18n::tf("menu.ctx.remote_site_mgr"),
            ),
            (file_menu, MF_SEPARATOR, 0, ""),
            (
                file_menu,
                MF_STRING,
                MENU_FILE_REMOVE,
                crate::ui::i18n::t("menu.file.remove"),
            ),
            (file_menu, MF_STRING, MENU_FILE_CLEAR, crate::ui::i18n::t("menu.file.clear_list")),
            (file_menu, MF_STRING, MENU_FILE_SWAP_PATHS, crate::ui::i18n::t("menu.file.swap_paths")),
            (file_menu, MF_SEPARATOR, 0, ""),
            (file_menu, MF_STRING, MENU_FILE_EXIT, crate::ui::i18n::t("menu.file.exit")),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_SETTINGS,
                crate::ui::i18n::t("menu.option.settings"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_DISCOVER_SMB,
                crate::ui::i18n::t("menu.tools.discover_smb"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_LISTING,
                crate::ui::i18n::t("menu.tools.listing"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_PREVIEW_DIFF,
                crate::ui::i18n::t("menu.tools.preview_diff"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_PREFLIGHT,
                crate::ui::i18n::t("menu.tools.preflight"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_UNDO_LAST,
                crate::ui::i18n::t("menu.tools.undo_last"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_MANIFEST_SCRUB,
                crate::ui::i18n::t("menu.tools.manifest_scrub"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_EXPORT_REPORT,
                crate::ui::i18n::t("menu.tools.export_report"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_FILTER,
                crate::ui::i18n::t("menu.tools.filter"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_CLEAR_FILTER,
                crate::ui::i18n::t("menu.tools.clear_filter"),
            ),
            (
                tools_menu,
                MF_STRING | if self.settings.always_on_top { MF_CHECKED } else { MF_UNCHECKED },
                MENU_TOOLS_ALWAYS_ON_TOP,
                crate::ui::i18n::t("menu.tools.always_on_top"),
            ),
            (
                tools_menu,
                MF_STRING | if crate::platform::security::is_process_elevated() { MF_GRAYED } else { MF_ENABLED },
                MENU_TOOLS_ELEVATE,
                if crate::platform::security::is_process_elevated() {
                    crate::ui::i18n::t("menu.tools.elevated")
                } else {
                    crate::ui::i18n::t("menu.tools.elevate")
                },
            ),
            (tools_menu, MF_SEPARATOR, 0, ""),
            (
                tools_menu,
                MF_POPUP,
                theme_menu.0 as u32,
                crate::ui::i18n::t("menu.option.theme"),
            ),
            (
                tools_menu,
                MF_POPUP,
                language_menu.0 as u32,
                crate::ui::i18n::t("menu.option.language"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_FONT,
                crate::ui::i18n::t("font.title"),
            ),
            (
                tools_menu,
                MF_STRING | if self.console_open { MF_CHECKED } else { MF_UNCHECKED },
                MENU_TOOLS_CONSOLE_DRAWER,
                crate::ui::i18n::t("menu.tools.console_drawer"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_CONSOLE_NATIVE,
                crate::ui::i18n::t("menu.tools.console_native"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_PHONE_REMOTE,
                crate::ui::i18n::t("lan.remote.title"),
            ),
            (
                tools_menu,
                MF_STRING | if self.settings.developer_mode { MF_CHECKED } else { MF_UNCHECKED },
                MENU_TOOLS_DEV_HUD,
                crate::ui::i18n::t("menu.tools.dev_hud"),
            ),
            (tools_menu, MF_SEPARATOR, 0, ""),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_INSTALL_SHELL,
                crate::ui::i18n::t("settings.integration.install"),
            ),
            (
                tools_menu,
                MF_STRING,
                MENU_TOOLS_REMOVE_SHELL,
                crate::ui::i18n::t("settings.integration.uninstall"),
            ),
            #[cfg(not(feature = "no-activation"))]
            (
                help_menu,
                MF_STRING,
                MENU_HELP_LICENSE,
                // Named for the action, not the noun: this is where a customer activates online.
                crate::ui::i18n::t("menu.help.activation"),
            ),
            (
                help_menu,
                MF_STRING,
                MENU_HELP_CHECK_UPDATES,
                crate::ui::i18n::t("menu.help.updates"),
            ),
            (help_menu, MF_SEPARATOR, 0, ""),
            (help_menu, MF_STRING, MENU_HELP_WELCOME, crate::ui::i18n::t("menu.help.welcome")),
            (help_menu, MF_STRING, MENU_HELP_TOUR, crate::ui::i18n::t("menu.help.tour")),
            (help_menu, MF_STRING, MENU_HELP_SHORTCUTS, crate::ui::i18n::t("menu.help.shortcuts")),
            (help_menu, MF_STRING, MENU_HELP_WHATS_NEW, crate::ui::i18n::t("menu.help.whats_new")),
            (help_menu, MF_STRING, MENU_HELP_ABOUT, crate::ui::i18n::t("menu.help.about")),
        ] {
            let wide = to_wide(text);
            // SAFETY: the menu handles and strings are live for the call.
            unsafe {
                let _ = AppendMenuW(menu, flags, id as usize, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
        for (menu, title) in [
            (file_menu, crate::ui::i18n::t("menu.file")),
            (job_menu, crate::ui::i18n::t("menu.jobmng")),
            (mode_menu, crate::ui::i18n::t("menu.mode")),
            (tools_menu, crate::ui::i18n::t("menu.option")),
            (help_menu, crate::ui::i18n::t("menu.help")),
        ] {
            let wide = to_wide(title);
            // SAFETY: the parent menu handle and strings are live.
            unsafe {
                let _ = AppendMenuW(
                    bar,
                    MF_POPUP,
                    menu.0 as usize,
                    PCWSTR::from_raw(wide.as_ptr()),
                );
                // The `⋯` flyout is a real popup menu holding the same five submenus: Windows
                // measures a popup from its own items, so this is what gives the flyout its width.
                let _ = AppendMenuW(
                    app_menu,
                    MF_POPUP,
                    menu.0 as usize,
                    PCWSTR::from_raw(wide.as_ptr()),
                );
            }
        }

        if !self.menu_bar.is_invalid() {
            // SAFETY: the previous menus belong to this window.
            unsafe {
                let _ = SetMenu(self.hwnd, None);
                let _ = DestroyMenu(self.menu_bar);
            }
        }
        if !self.app_menu.is_invalid() {
            // SAFETY: the previous wrapper owns no submenus (they belong to `menu_bar`).
            unsafe {
                let _ = DestroyMenu(self.app_menu);
            }
        }
        self.menu_bar = bar;
        self.app_menu = app_menu;
        // The menu is deliberately never attached with SetMenu: the Fluent shell has no OS menu
        // strip. The bar and its `⋯` wrapper are popped up from the title bar, so every
        // `WM_COMMAND` id keeps its handler and its enabled state.
        // SAFETY: the window is live; detaching the previous bar is optional but keeps the client
        // area free of a non-client strip.
        unsafe {
            let _ = SetMenu(self.hwnd, None);
        }
    }

    /// Posts a window system command, so the existing `WM_SYSCOMMAND` handling decides.
    fn post_syscommand(&self, command: usize) {
        if self.hwnd.is_invalid() {
            return;
        }
        // SAFETY: the window is live; the command is a documented system command id.
        unsafe {
            let _ = PostMessageW(self.hwnd, WM_SYSCOMMAND, WPARAM(command), LPARAM(0));
        }
    }

    /// Pops the application menu up under the title bar's `⋯` button.
    ///
    /// The wrapper popup holds the bar's five submenus; popping `menu_bar` itself made Windows
    /// measure the bar as one popup item and the flyout came out 3 DIP wide with no visible text.
    /// Command ids and enabled/checked state stay exactly as before.
    fn open_app_menu(&mut self) {
        if self.app_menu.is_invalid() || self.hwnd.is_invalid() {
            return;
        }
        self.update_menu_state();
        let anchor = self.layout.app_menu_button;
        let mut point = POINT {
            // Right-aligned with the button so the flyout never runs off the window.
            x: theme::px(anchor.right, self.dpi),
            y: theme::px(anchor.bottom, self.dpi),
        };
        // SAFETY: the window is live; the point is converted in place.
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut point);
        }
        // SAFETY: the popup is owned by this window and the anchor point is live.
        let command = unsafe {
            TrackPopupMenu(
                self.app_menu,
                TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN,
                point.x,
                point.y,
                0,
                self.hwnd,
                None,
            )
        }
        .0;
        if command != 0 {
            self.on_command(command as i32, 0);
        }
        self.invalidate();
    }

    fn update_menu_state(&mut self) {
        if self.menu_bar.is_invalid() {
            return;
        }
        let running = self.running;
        let any_selected = self.any_selected();
        let has_entries = !self.entries.is_empty();
        // The menu is only ever shown as a popup and `EnableMenuItem` needs the menu that owns the
        // item, so the state is applied to the bar and to every submenu it contains.
        let mut menus = vec![self.menu_bar];
        // SAFETY: `self.menu_bar` is a live menu handle.
        let submenu_count = unsafe { GetMenuItemCount(self.menu_bar) };
        for index in 0..submenu_count.max(0) {
            // SAFETY: the menu is live and the index is in range.
            let submenu = unsafe { GetSubMenu(self.menu_bar, index) };
            if !submenu.is_invalid() {
                menus.push(submenu);
            }
        }
        let enable = |command: u32, enabled: bool| {
            for menu in &menus {
                // SAFETY: every handle in `menus` is a live menu.
                unsafe {
                    let _ = EnableMenuItem(
                        *menu,
                        command,
                        MENU_ITEM_FLAGS(
                            MF_BYCOMMAND.0 | if enabled { MF_ENABLED.0 } else { MF_GRAYED.0 },
                        ),
                    );
                }
            }
        };
        enable(MENU_FILE_ADD_FILES, !running);
        enable(MENU_FILE_ADD_FOLDER, !running);
        enable(MENU_FILE_ADD_FTP, !running);
        enable(MENU_FILE_DEST_FTP, !running);
        enable(MENU_FILE_REMOVE, !running && any_selected);
        enable(MENU_FILE_CLEAR, !running && has_entries);
        enable(MENU_FILE_SWAP_PATHS, !running && (has_entries || !self.destination.is_empty()));
        enable(MENU_FILE_EXIT, true);
        enable(MENU_JOBMNG_MANAGE, true);
        enable(MENU_JOBMNG_SCHEDULER, true);
        enable(MENU_JOBMNG_FTP, true);
        enable(MENU_TOOLS_SETTINGS, true);
        enable(MENU_TOOLS_LISTING, !running && has_entries && !self.destination.is_empty());
        enable(MENU_TOOLS_PREVIEW_DIFF, !running && has_entries && !self.destination.is_empty());
        enable(MENU_TOOLS_PREFLIGHT, !running && has_entries && !self.destination.is_empty());
        enable(MENU_TOOLS_UNDO_LAST, !running);
        enable(MENU_TOOLS_MANIFEST_SCRUB, !running && !self.destination.is_empty());
        enable(MENU_TOOLS_EXPORT_REPORT, !running && has_entries);
        enable(MENU_TOOLS_FILTER, has_entries);
        enable(MENU_TOOLS_CLEAR_FILTER, !self.filter_query.is_empty());
        enable(MENU_TOOLS_ALWAYS_ON_TOP, true);
        enable(MENU_TOOLS_ELEVATE, !crate::platform::security::is_process_elevated());
        enable(MENU_TOOLS_INSTALL_SHELL, true);
        enable(MENU_TOOLS_REMOVE_SHELL, true);
        enable(MENU_TOOLS_FONT, true);
        enable(MENU_TOOLS_CONSOLE_DRAWER, true);
        enable(MENU_TOOLS_CONSOLE_NATIVE, true);
        enable(MENU_TOOLS_PHONE_REMOTE, true);
        enable(MENU_TOOLS_DEV_HUD, true);
        // Lock transfer mode switching in the menu while a transfer is actively running so UI
        // labels and engine mode cannot diverge mid-run.
        for idx in 0..12u32 {
            enable(MENU_MODE_BASE + idx, !running);
        }
        // Sync all radio dots and checkmarks so `⋯` menu state always matches UI/Settings state.
        let cur_mode_idx = crate::core::types::TransferMode::ALL
            .iter()
            .position(|&m| m == self.transfer_mode)
            .unwrap_or(1) as u32;
        let cur_theme_idx = match self.theme_mode {
            ThemeMode::System => 0u32,
            ThemeMode::Light => 1u32,
            ThemeMode::Dark => 2u32,
        };
        let cur_lang_idx = crate::ui::i18n::Language::ALL
            .iter()
            .position(|&l| l == crate::ui::i18n::current_language())
            .unwrap_or(0) as u32;
        for menu in &menus {
            unsafe {
                let _ = CheckMenuRadioItem(
                    *menu,
                    MENU_MODE_BASE,
                    MENU_MODE_BASE + 11,
                    MENU_MODE_BASE + cur_mode_idx,
                    MF_BYCOMMAND.0,
                );
                let _ = CheckMenuRadioItem(
                    *menu,
                    MENU_THEME_SYSTEM,
                    MENU_THEME_DARK,
                    MENU_THEME_SYSTEM + cur_theme_idx,
                    MF_BYCOMMAND.0,
                );
                let _ = CheckMenuRadioItem(
                    *menu,
                    MENU_LANG_BASE,
                    MENU_LANG_BASE + 5,
                    MENU_LANG_BASE + cur_lang_idx,
                    MF_BYCOMMAND.0,
                );
                let _ = CheckMenuItem(
                    *menu,
                    MENU_TOOLS_ALWAYS_ON_TOP,
                    MF_BYCOMMAND.0
                        | if self.settings.always_on_top {
                            MF_CHECKED.0
                        } else {
                            MF_UNCHECKED.0
                        },
                );
                let _ = CheckMenuItem(
                    *menu,
                    MENU_TOOLS_CONSOLE_DRAWER,
                    MF_BYCOMMAND.0
                        | if self.console_open {
                            MF_CHECKED.0
                        } else {
                            MF_UNCHECKED.0
                        },
                );
                let _ = CheckMenuItem(
                    *menu,
                    MENU_TOOLS_DEV_HUD,
                    MF_BYCOMMAND.0
                        | if self.settings.developer_mode {
                            MF_CHECKED.0
                        } else {
                            MF_UNCHECKED.0
                        },
                );
            }
        }
        enable(MENU_HELP_LICENSE, true);
        enable(MENU_HELP_CHECK_UPDATES, true);
        enable(MENU_HELP_TOUR, true);
        enable(MENU_HELP_WELCOME, true);
        enable(MENU_HELP_SHORTCUTS, true);
        enable(MENU_HELP_WHATS_NEW, true);
        enable(MENU_HELP_ABOUT, true);
        // SAFETY: the window is live; DrawMenuBar re-renders the enabled state.
        if !self.hwnd.is_invalid() && unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            unsafe {
                let _ = DrawMenuBar(self.hwnd);
            }
        }
    }

    fn on_menu_command(&mut self, command: u32) {
        self.hide_tooltip();
        match command {
            MENU_FILE_ADD_FILES => {
                if !self.running {
                    self.add_files_dialog();
                }
            }
            MENU_FILE_ADD_FOLDER => {
                if !self.running {
                    self.add_folder_dialog();
                }
            }
            MENU_FILE_ADD_FTP => {
                if !self.running {
                    self.open_ftp_dialog(false);
                }
            }
            MENU_FILE_DEST_FTP => {
                if !self.running {
                    self.open_ftp_dialog(true);
                }
            }
            MENU_FILE_REMOVE => {
                if !self.running {
                    self.remove_selected();
                }
            }
            MENU_FILE_CLEAR => {
                if !self.running {
                    self.clear_entries();
                }
            }
            MENU_FILE_SWAP_PATHS => {
                self.swap_source_destination();
            }
            MENU_FILE_EXIT => self.exit_application(),
            MENU_TOOLS_SETTINGS => self.open_settings(),
            MENU_TOOLS_LISTING => {
                if !self.running {
                    self.start_listing_simulation();
                }
            }
            MENU_TOOLS_PREVIEW_DIFF => {
                if !self.running {
                    self.run_preview_diff_dialog();
                }
            }
            MENU_TOOLS_PREFLIGHT => {
                if !self.running {
                    self.run_preflight_dialog();
                }
            }
            MENU_TOOLS_UNDO_LAST => {
                if !self.running {
                    self.run_undo_last_dialog();
                }
            }
            MENU_TOOLS_MANIFEST_SCRUB => {
                if !self.running {
                    self.run_manifest_scrub_dialog();
                }
            }
            MENU_TOOLS_EXPORT_REPORT => {
                if !self.running {
                    self.export_run_report_dialog();
                }
            }
            MENU_TOOLS_FILTER => self.prompt_search_filter(),
            MENU_TOOLS_CLEAR_FILTER => self.clear_search_filter(),
            MENU_TOOLS_ALWAYS_ON_TOP => {
                self.settings.always_on_top = !self.settings.always_on_top;
                let _ = self.settings.save();
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        if self.settings.always_on_top {
                            windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST
                        },
                        0,
                        0,
                        0,
                        0,
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
                    );
                }
                self.create_menu_bar();
            }
            MENU_TOOLS_ELEVATE => {
                if !crate::platform::security::is_process_elevated() {
                    let mut args = Vec::new();
                    if !self.destination.is_empty() {
                        args.push(format!("--dest=\"{}\"", self.destination));
                    }
                    let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                    if crate::platform::security::relaunch_elevated(&args_ref) {
                        self.exit_application();
                    }
                }
            }
            MENU_TOOLS_INSTALL_SHELL => self.set_explorer_menu(true),
            MENU_TOOLS_REMOVE_SHELL => self.set_explorer_menu(false),
            MENU_THEME_SYSTEM => {
                self.theme_mode = ThemeMode::System;
                self.settings.theme_mode = "system".to_owned();
                let _ = self.settings.save();
                let dark = is_system_dark_mode();
                crate::ui::fluent_dialog::set_ui_dark_mode(dark);
                update_window_dark_mode(self.hwnd, dark);
                self.rebuild_edit_brush();
                if !self.edit.is_invalid() {
                    unsafe {
                        let _ = InvalidateRect(self.edit, None, BOOL(1));
                    }
                }
                self.update_menu_state();
                self.rebuild_settings_view_if_stale();
                self.invalidate();
            }
            MENU_THEME_LIGHT => {
                self.theme_mode = ThemeMode::Light;
                self.settings.theme_mode = "light".to_owned();
                let _ = self.settings.save();
                crate::ui::fluent_dialog::set_ui_dark_mode(false);
                update_window_dark_mode(self.hwnd, false);
                self.rebuild_edit_brush();
                if !self.edit.is_invalid() {
                    unsafe {
                        let _ = InvalidateRect(self.edit, None, BOOL(1));
                    }
                }
                self.update_menu_state();
                self.rebuild_settings_view_if_stale();
                self.invalidate();
            }
            MENU_THEME_DARK => {
                self.theme_mode = ThemeMode::Dark;
                self.settings.theme_mode = "dark".to_owned();
                let _ = self.settings.save();
                crate::ui::fluent_dialog::set_ui_dark_mode(true);
                update_window_dark_mode(self.hwnd, true);
                self.rebuild_edit_brush();
                if !self.edit.is_invalid() {
                    unsafe {
                        let _ = InvalidateRect(self.edit, None, BOOL(1));
                    }
                }
                self.update_menu_state();
                self.rebuild_settings_view_if_stale();
                self.invalidate();
            }
            MENU_JOBMNG_MANAGE => {
                self.open_job_dialog();
            }
            MENU_JOBMNG_SCHEDULER => {
                // The in-app Scheduled Tasks UI (ui-dev, t16) is not in this build yet: the Job
                // Manager is the placeholder and can already register/remove the task entries.
                if !crate::ui::job_dialog::show_scheduler_ui(
                    self.hwnd,
                    self.is_dark(),
                    self.dpi,
                ) {
                    self.open_job_dialog();
                }
            }
            MENU_JOBMNG_FTP => {
                self.open_ftp_dialog(true);
            }
            id if (MENU_MODE_BASE..MENU_MODE_BASE + 12).contains(&id) => {
                if !self.running {
                    let idx = (id - MENU_MODE_BASE) as usize;
                    if let Some(&mode) = crate::core::types::TransferMode::ALL.get(idx) {
                        self.set_transfer_mode(mode);
                    }
                }
            }
            id if (MENU_LANG_BASE..MENU_LANG_BASE + 6).contains(&id) => {
                let lang_idx = (id - MENU_LANG_BASE) as usize;
                if let Some(&lang) = crate::ui::i18n::Language::ALL.get(lang_idx) {
                    crate::ui::i18n::set_current_language(lang);
                    self.settings.language = lang.code().to_string();
                    let snapshot = self.settings.clone();
                    std::thread::spawn(move || {
                        let _ = snapshot.save();
                    });
                    self.update_cue_banner();
                    self.create_menu_bar();
                    self.update_tray_text();
                    self.close_settings_view_after_language_change();
                    self.invalidate();
                }
            }
            MENU_TOOLS_FONT => {
                self.open_font_dialog();
            }
            MENU_TOOLS_DISCOVER_SMB => {
                let hwnd_raw = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let hosts = crate::platform::smb_discovery::discover_smb_hosts(
                        std::time::Duration::from_secs(2),
                    );
                    let ptr = Box::into_raw(Box::new(hosts));
                    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
                    unsafe {
                        if PostMessageW(
                            hwnd,
                            crate::platform::smb_discovery::WM_SMB_DISCOVERY_DONE,
                            WPARAM(0),
                            LPARAM(ptr as isize),
                        )
                        .is_err()
                        {
                            drop(Box::from_raw(ptr));
                        }
                    }
                });
            }
            MENU_TOOLS_CONSOLE_DRAWER => {
                self.set_console_drawer_open(!self.console_open);
            }
            MENU_TOOLS_CONSOLE_NATIVE => {
                let _ = crate::platform::console::toggle_console();
            }
            MENU_TOOLS_PHONE_REMOTE => {
                self.open_phone_remote_dialog();
            }
            MENU_TOOLS_DEV_HUD => {
                self.settings.developer_mode = !self.settings.developer_mode;
                let _ = self.settings.save();
                self.update_menu_state();
                self.invalidate();
            }
            MENU_HELP_LICENSE => self.open_license_dialog(),
            MENU_HELP_CHECK_UPDATES => self.check_for_updates(true),
            MENU_HELP_TOUR => self.open_onboarding_guide(),
            MENU_HELP_WELCOME => self.run_welcome_wizard(),
            MENU_HELP_SHORTCUTS => {
                crate::ui::whats_new_dialog::show_shortcuts_dialog(
                    self.hwnd,
                    self.is_dark(),
                    self.dpi,
                    &self.settings,
                );
            }
            MENU_HELP_WHATS_NEW => {
                crate::ui::whats_new_dialog::show_whats_new_dialog(
                    self.hwnd,
                    self.is_dark(),
                    self.dpi,
                );
            }
            MENU_HELP_ABOUT => self.show_about(),
            _ => {}
        }
    }

    pub fn is_dark(&self) -> bool {
        match self.theme_mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => is_system_dark_mode(),
        }
    }

    fn open_job_dialog(&mut self) {
        let sources = self.entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>().join(";");
        let dest = self.destination.clone();
        let mode = self.transfer_mode.label();
        let is_dark = self.is_dark();
        let res = crate::ui::job_dialog::show_job_dialog(self.hwnd, &sources, &dest, mode, is_dark, self.dpi);
        if let Some(loaded) = res.loaded_job {
            self.clear_entries();
            let paths: Vec<String> = loaded.source.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            self.add_paths(&paths);
            self.set_destination(&loaded.destination);
            for m in crate::core::types::TransferMode::ALL {
                if m.label() == loaded.mode || Self::transfer_mode_display_name(m) == loaded.mode {
                    self.set_transfer_mode(m);
                    break;
                }
            }
            self.invalidate();
        }
    }

    fn open_ftp_dialog(&mut self, _is_dest: bool) {
        self.saved_mounts_cache = crate::core::remote::credentials::load_sites();
        self.navigate_to(TAB_REMOTE_SITES);
        if self.site_ws.draft.protocol == "unc" {
            self.start_remote_smb_scan();
        }
        self.compute_layout_internal();
        self.invalidate();
    }

    fn create_workspace_edits(&mut self) {
        if self.hwnd.is_invalid() {
            return;
        }
        let edit_class = to_wide("EDIT");
        let empty = to_wide("");
        let mk = |id: i32, extra_bits: u32| -> HWND {
            let hmenu = HMENU(id as isize as *mut core::ffi::c_void);
            let ctrl = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR::from_raw(edit_class.as_ptr()),
                    PCWSTR::from_raw(empty.as_ptr()),
                    ws(&[
                        WS_CHILD.0,
                        WS_TABSTOP.0,
                        ES_AUTOHSCROLL as u32,
                        ES_LEFT as u32,
                        extra_bits,
                    ]),
                    0,
                    0,
                    10,
                    10,
                    Some(&self.hwnd),
                    Some(&hmenu),
                    self.instance,
                    None,
                )
            }
            .unwrap_or_default();
            if !ctrl.is_invalid() {
                unsafe {
                    let _ = SendMessageW(
                        ctrl,
                        WM_SETFONT,
                        WPARAM(self.edit_font.0 as usize),
                        LPARAM(1),
                    );
                }
            }
            ctrl
        };
        self.site_ws.name_edit = mk(SITE_NAME_EDIT_ID, 0);
        self.site_ws.host_edit = mk(SITE_HOST_EDIT_ID, 0);
        self.site_ws.port_edit = mk(SITE_PORT_EDIT_ID, ES_NUMBER as u32);
        self.site_ws.user_edit = mk(SITE_USER_EDIT_ID, 0);
        self.site_ws.pass_edit = mk(SITE_PASS_EDIT_ID, ES_PASSWORD as u32);
        self.site_ws.path_edit = mk(SITE_PATH_EDIT_ID, 0);
        self.site_ws.timeout_edit = mk(SITE_TIMEOUT_EDIT_ID, ES_NUMBER as u32);
        self.site_ws.keepalive_edit = mk(SITE_KEEPALIVE_EDIT_ID, ES_NUMBER as u32);
        self.lan_ws.manual_ip_edit = mk(LAN_MANUAL_IP_EDIT_ID, 0);
        if !self.lan_ws.manual_ip_edit.is_invalid() {
            let cue = to_wide("192.168.1.50:53318");
            unsafe {
                let _ = SendMessageW(
                    self.lan_ws.manual_ip_edit,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(cue.as_ptr() as isize),
                );
            }
        }
        if !self.unattended && !self.self_test_mode {
            let lan_cfg =
                crate::net_transfer::udp_transport::LanTransferConfig::from_settings(&self.settings);
            let svc = crate::net_transfer::engine::LanTransferService::start_with_config(
                self.hwnd.0 as isize,
                MSG_LAN_EVENT,
                lan_cfg,
            );
            self.lan_ws.active_port = svc.active_port();
            self.lan_ws.service = Some(svc);
        }

        if !self.saved_mounts_cache.is_empty() {
            self.select_workspace_site(0);
        } else {
            self.new_workspace_site();
        }
    }

    fn get_child_edit_text(ctrl: HWND) -> String {
        if ctrl.is_invalid() {
            return String::new();
        }
        let len = unsafe { GetWindowTextLengthW(ctrl) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let actual = unsafe { GetWindowTextW(ctrl, &mut buf) };
        if actual <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..actual as usize])
    }

    fn set_child_edit_text(ctrl: HWND, text: &str) {
        if !ctrl.is_invalid() {
            let wide = to_wide(text);
            unsafe {
                let _ = SetWindowTextW(ctrl, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
    }

    fn set_site_port_auto(&mut self, port_str: &str) {
        self.site_ws.suppress_port_track = true;
        Self::set_child_edit_text(self.site_ws.port_edit, port_str);
        self.site_ws.suppress_port_track = false;
    }

    fn position_or_hide_edit(&self, ctrl: HWND, visible: bool, outer: D2D_RECT_F) {
        if ctrl.is_invalid() {
            return;
        }
        if !visible || theme::is_empty(outer) {
            unsafe {
                let _ = ShowWindow(ctrl, SW_HIDE);
            }
            return;
        }
        let inner = Self::center_edit_rect_dip(outer, 8.0, 8.0);
        unsafe {
            let _ = ShowWindow(ctrl, SW_SHOW);
            let _ = SetWindowPos(
                ctrl,
                None,
                theme::px(inner.left, self.dpi),
                theme::px(inner.top, self.dpi),
                theme::px(theme::width(inner), self.dpi).max(10),
                theme::px(theme::height(inner), self.dpi).max(10),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn update_workspace_edits_position(&mut self) {
        let modal_open = self.modal_kind != crate::ui::renderer::FluentModalKind::None;
        let in_sites = !self.startup_preparing
            && !self.composer_open
            && !modal_open
            && !self.onboarding_open
            && self.fluent_sidebar_tab == TAB_REMOTE_SITES;
        let vis = crate::ui::remote_protocol_ui::ProtocolFieldVisibility::for_protocol(
            &self.site_ws.draft.protocol,
        );
        let tab0 = in_sites && self.site_ws.active_tab == 0;
        let tab1 = in_sites && self.site_ws.active_tab == 1;

        self.position_or_hide_edit(self.site_ws.name_edit, tab0, self.layout.site_field_name);
        self.position_or_hide_edit(
            self.site_ws.host_edit,
            tab0 && vis.show_host_port,
            self.layout.site_field_host,
        );
        self.position_or_hide_edit(
            self.site_ws.port_edit,
            tab0 && vis.show_host_port,
            self.layout.site_field_port,
        );
        let is_unc = self.site_ws.draft.protocol == "unc";
        let show_creds = vis.show_credentials || (is_unc && self.site_ws.unc_custom_auth);
        self.position_or_hide_edit(
            self.site_ws.user_edit,
            tab0 && show_creds,
            if is_unc {
                self.layout.site_unc_field_user
            } else {
                self.layout.site_field_user
            },
        );
        self.position_or_hide_edit(
            self.site_ws.pass_edit,
            tab0 && show_creds,
            if is_unc {
                self.layout.site_unc_field_pass
            } else {
                self.layout.site_field_pass
            },
        );
        self.position_or_hide_edit(self.site_ws.path_edit, tab0, self.layout.site_field_path);
        self.position_or_hide_edit(
            self.site_ws.timeout_edit,
            tab1,
            self.layout.site_field_timeout,
        );
        self.position_or_hide_edit(
            self.site_ws.keepalive_edit,
            tab1,
            self.layout.site_field_keepalive_secs,
        );
        let in_lan = lan_manual_ip_edit_visible(
            self.startup_preparing,
            self.composer_open,
            modal_open,
            self.onboarding_open,
            self.fluent_sidebar_tab,
            self.lan_peer_drop_page_open,
            self.lan_ws.p2p_live,
        );
        self.position_or_hide_edit(
            self.lan_ws.manual_ip_edit,
            in_lan,
            self.layout.lan_manual_ip_field,
        );
    }

    fn sync_draft_from_site_edits(&mut self) {
        use crate::ui::remote_protocol_ui::{
            default_port_for, protocol_uses_tls, ProtocolFieldVisibility,
        };
        if self.site_ws.name_edit.is_invalid() {
            return;
        }
        let proto = self.site_ws.draft.protocol.clone();
        let vis = ProtocolFieldVisibility::for_protocol(&proto);
        self.site_ws.draft.name = Self::get_child_edit_text(self.site_ws.name_edit)
            .trim()
            .to_string();
        self.site_ws.draft.host = Self::get_child_edit_text(self.site_ws.host_edit)
            .trim()
            .to_string();
        self.site_ws.draft.port = Self::get_child_edit_text(self.site_ws.port_edit)
            .trim()
            .parse::<u16>()
            .unwrap_or_else(|_| default_port_for(&proto));
        let keep_creds =
            vis.show_credentials || (proto == "unc" && self.site_ws.unc_custom_auth);
        self.site_ws.draft.user = if keep_creds {
            Self::get_child_edit_text(self.site_ws.user_edit)
                .trim()
                .to_string()
        } else {
            String::new()
        };
        let raw_pass = Self::get_child_edit_text(self.site_ws.pass_edit);
        self.site_ws.draft.encrypted_password = if !keep_creds || raw_pass.is_empty() {
            String::new()
        } else {
            crate::core::remote::credentials::encrypt_password(&raw_pass).unwrap_or_default()
        };
        let path = Self::get_child_edit_text(self.site_ws.path_edit)
            .trim()
            .to_string();
        self.site_ws.draft.remote_path = if path.is_empty() {
            "/".to_string()
        } else {
            path
        };
        self.site_ws.draft.timeout_secs = Self::get_child_edit_text(self.site_ws.timeout_edit)
            .trim()
            .parse::<u32>()
            .unwrap_or(30)
            .clamp(3, 600);
        self.site_ws.draft.keepalive_secs = Self::get_child_edit_text(self.site_ws.keepalive_edit)
            .trim()
            .parse::<u32>()
            .unwrap_or(30)
            .clamp(5, 600);
        self.site_ws.draft.use_ssl = protocol_uses_tls(&proto);
        if !vis.show_passive {
            self.site_ws.draft.passive = false;
        }
        if !vis.show_untrusted_cert {
            self.site_ws.draft.accept_untrusted_certs = false;
        }
    }

    fn load_draft_into_site_edits(&mut self) {
        let site = self.site_ws.draft.clone();
        Self::set_child_edit_text(self.site_ws.name_edit, &site.name);
        Self::set_child_edit_text(self.site_ws.host_edit, &site.host);
        let port_str = if site.protocol == "unc" || site.port == 0 {
            String::new()
        } else {
            site.port.to_string()
        };
        self.set_site_port_auto(&port_str);
        self.site_ws.port_manually_edited = false;
        Self::set_child_edit_text(self.site_ws.user_edit, &site.user);
        let dec =
            crate::core::remote::credentials::decrypt_password(&site.encrypted_password)
                .unwrap_or_default();
        Self::set_child_edit_text(self.site_ws.pass_edit, &dec);
        Self::set_child_edit_text(self.site_ws.path_edit, &site.remote_path);
        Self::set_child_edit_text(
            self.site_ws.timeout_edit,
            &site.timeout_secs.max(5).to_string(),
        );
        Self::set_child_edit_text(
            self.site_ws.keepalive_edit,
            &site.keepalive_secs.max(5).to_string(),
        );
        self.site_ws.anonymous = site.user.eq_ignore_ascii_case("anonymous");
        self.site_ws.unc_custom_auth = site.protocol == "unc" && !site.user.is_empty();
    }

    fn open_remote_sites_workspace(&mut self) {
        self.saved_mounts_cache = crate::core::remote::credentials::load_sites();
        if self.site_ws.selected_idx < 0 && !self.saved_mounts_cache.is_empty() {
            self.select_workspace_site(0);
        }
        self.navigate_to(TAB_REMOTE_SITES);
    }

    fn select_workspace_site(&mut self, index: usize) {
        let Some(site) = self.saved_mounts_cache.get(index).cloned() else {
            return;
        };
        self.site_ws.selected_idx = index as i32;
        self.site_ws.draft = site;
        self.site_ws.status_text.clear();
        self.load_draft_into_site_edits();
        self.update_workspace_edits_position();
        self.invalidate();
    }

    fn new_workspace_site(&mut self) {
        self.site_ws.selected_idx = -1;
        self.site_ws.draft = crate::core::remote::credentials::FtpSite::default();
        self.site_ws.status_text.clear();
        self.load_draft_into_site_edits();
        self.update_workspace_edits_position();
        self.invalidate();
    }

    fn delete_workspace_site(&mut self) {
        let idx = self.site_ws.selected_idx;
        if idx < 0 || (idx as usize) >= self.saved_mounts_cache.len() {
            return;
        }
        let removed = self.saved_mounts_cache.remove(idx as usize);
        let _ = crate::core::remote::credentials::save_sites(&self.saved_mounts_cache);
        self.site_ws.status_text = crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("ftp.status.site_deleted"),
            &[&removed.name],
        );
        if !self.saved_mounts_cache.is_empty() {
            let next = (idx as usize).min(self.saved_mounts_cache.len() - 1);
            self.select_workspace_site(next);
        } else {
            self.new_workspace_site();
        }
    }

    fn save_workspace_site(&mut self) -> Option<usize> {
        self.sync_draft_from_site_edits();
        let proto = self.site_ws.draft.protocol.as_str();
        if proto == "unc" {
            if !self.site_ws.draft.remote_path.starts_with("\\\\") {
                self.site_ws.status_text = crate::ui::i18n::t("mount.dialog.unc_hint").to_string();
                self.invalidate();
                return None;
            }
            if self.site_ws.draft.name.is_empty() {
                self.site_ws.draft.name = self.site_ws.draft.remote_path.clone();
            }
        } else {
            if self.site_ws.draft.host.is_empty() {
                self.site_ws.status_text = crate::ui::i18n::tf("ftp.status.host_required").to_string();
                self.invalidate();
                return None;
            }
            if self.site_ws.draft.name.is_empty() {
                self.site_ws.draft.name = self.site_ws.draft.host.clone();
                Self::set_child_edit_text(self.site_ws.name_edit, &self.site_ws.draft.name);
            }
        }
        let site = self.site_ws.draft.clone();
        let saved_idx = if self.site_ws.selected_idx >= 0
            && (self.site_ws.selected_idx as usize) < self.saved_mounts_cache.len()
        {
            let i = self.site_ws.selected_idx as usize;
            self.saved_mounts_cache[i] = site;
            i
        } else if let Some(pos) = self
            .saved_mounts_cache
            .iter()
            .position(|s| s.name == site.name)
        {
            self.saved_mounts_cache[pos] = site;
            self.site_ws.selected_idx = pos as i32;
            pos
        } else {
            self.saved_mounts_cache.push(site);
            let i = self.saved_mounts_cache.len() - 1;
            self.site_ws.selected_idx = i as i32;
            i
        };
        match crate::core::remote::credentials::save_sites(&self.saved_mounts_cache) {
            Ok(()) => {
                self.site_ws.status_text = crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("ftp.status.site_saved"),
                    &[&self.site_ws.draft.name],
                );
            }
            Err(e) => {
                self.site_ws.status_text = crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("ftp.status.save_failed"),
                    &[&e],
                );
            }
        }
        self.compute_layout_internal();
        self.invalidate();
        Some(saved_idx)
    }

    fn mount_workspace_site(&mut self) {
        let Some(saved_idx) = self.save_workspace_site() else {
            return;
        };
        let Some(site) = self.saved_mounts_cache.get(saved_idx).cloned() else {
            return;
        };
        if site.protocol == "unc" && !site.user.is_empty() {
            let pass =
                crate::core::remote::credentials::decrypt_password(&site.encrypted_password)
                    .unwrap_or_default();
            if let Err(err) = crate::platform::smb_discovery::connect_smb_share(
                &site.remote_path,
                &site.user,
                &pass,
            ) {
                self.site_ws.status_text = crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("ftp.unc.auth_failed"),
                    &[&err],
                );
                self.invalidate();
                return;
            }
        }
        let target_id = crate::ui::mounts::mount_identity(&site);
        let all = self.all_mounts();
        if let Some(pos) = all
            .iter()
            .position(|(s, _)| crate::ui::mounts::mount_identity(s) == target_id)
        {
            self.open_mount_browser(pos);
        }
    }

    fn test_workspace_site(&mut self) {
        if self.site_ws.testing {
            return;
        }
        self.sync_draft_from_site_edits();
        let site = self.site_ws.draft.clone();
        let vis = crate::ui::remote_protocol_ui::ProtocolFieldVisibility::for_protocol(
            &site.protocol,
        );
        if vis.requires_pro && !self.is_pro() {
            self.site_ws.status_text = crate::ui::i18n::t("ftp.status.pro_required").to_string();
            self.invalidate();
            return;
        }
        if site.protocol == "unc" {
            if !site.user.is_empty() {
                let raw_pass = Self::get_child_edit_text(self.site_ws.pass_edit);
                if let Err(err) = crate::platform::smb_discovery::connect_smb_share(
                    &site.remote_path,
                    &site.user,
                    &raw_pass,
                ) {
                    self.site_ws.status_text = crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("ftp.unc.auth_failed"),
                        &[&err],
                    );
                    self.invalidate();
                    return;
                }
            }
            let ok = std::path::Path::new(&site.remote_path).exists();
            self.site_ws.status_text = if ok {
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("ftp.status.unc_ok"),
                    &[&site.remote_path],
                )
            } else {
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("ftp.status.unc_fail"),
                    &[&site.remote_path],
                )
            };
            self.invalidate();
            return;
        }
        if site.host.is_empty() {
            self.site_ws.status_text = crate::ui::i18n::tf("ftp.status.host_required").to_string();
            self.invalidate();
            return;
        }
        let raw_pass = Self::get_child_edit_text(self.site_ws.pass_edit);
        self.site_ws.testing = true;
        self.site_ws.test_gen = self.site_ws.test_gen.wrapping_add(1);
        let gen = self.site_ws.test_gen;
        let hwnd_raw = self.hwnd.0 as isize;
        let port_s = site.port.to_string();
        self.site_ws.status_text = crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("ftp.status.testing"),
            &[&site.host, &port_s, &site.protocol],
        );
        self.invalidate();

        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let proto = site.protocol.as_str();
            let msg = match proto {
                "sftp" => {
                    if site.user.is_empty() {
                        crate::ui::i18n::tf("ftp.status.sftp_user_req").to_string()
                    } else {
                        let opts = crate::core::remote::ssh::sftp::sftp_options_from(
                            &site.to_connect_options().sanitized(),
                            None,
                        );
                        let pass_opt = if raw_pass.is_empty() {
                            None
                        } else {
                            Some(raw_pass.as_str())
                        };
                        match crate::core::remote::SftpClient::new().and_then(|c| {
                            c.connect_with_options(&site.host, site.port, &site.user, pass_opt, opts)
                        }) {
                            Ok(mut s) => {
                                s.disconnect("test complete");
                                let ms = t0.elapsed().as_millis().to_string();
                                crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("ftp.status.conn_ok"),
                                    &[&ms, "SFTP"],
                                )
                            }
                            Err(e) => {
                                let masked = crate::core::remote::mask_url_password(&e);
                                crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("ftp.status.conn_fail"),
                                    &["SFTP", &masked],
                                )
                            }
                        }
                    }
                }
                "nfs" => {
                    let export = if site.remote_path.starts_with('/') {
                        site.remote_path.clone()
                    } else {
                        format!("/{}", site.remote_path)
                    };
                    match crate::core::remote::NfsClient::new()
                        .and_then(|c| c.connect(&site.host, site.port, 0, &export, 0, 0))
                    {
                        Ok(mut s) => {
                            s.disconnect("test complete");
                            let ms = t0.elapsed().as_millis().to_string();
                            crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("ftp.status.conn_ok"),
                                &[&ms, "NFSv3"],
                            )
                        }
                        Err(e) => crate::ui::i18n::fill_template(
                            crate::ui::i18n::tf("ftp.status.conn_fail"),
                            &["NFSv3", &e],
                        ),
                    }
                }
                "webdav" | "webdavs" => {
                    let use_ssl = proto == "webdavs";
                    let u_opt = if site.user.is_empty() {
                        None
                    } else {
                        Some(site.user.as_str())
                    };
                    let p_opt = if raw_pass.is_empty() {
                        None
                    } else {
                        Some(raw_pass.as_str())
                    };
                    match crate::core::remote::webdav::WebDavSession::connect(
                        &site.host,
                        site.port,
                        use_ssl,
                        u_opt,
                        p_opt,
                        site.accept_untrusted_certs,
                        "/",
                        site.timeout_secs.max(5),
                    )
                    .and_then(|session| session.probe())
                    {
                        Ok(()) => {
                            let ms = t0.elapsed().as_millis().to_string();
                            let tag = if use_ssl { "WebDAVS" } else { "WebDAV" };
                            crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("ftp.status.conn_ok"),
                                &[&ms, tag],
                            )
                        }
                        Err(e) => {
                            let masked = crate::core::remote::mask_url_password(&e);
                            crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("ftp.status.conn_fail"),
                                &["WebDAV", &masked],
                            )
                        }
                    }
                }
                _ => {
                    let use_ssl =
                        matches!(proto, "ftps" | "ftps_explicit" | "ftps_implicit");
                    let u_opt = if site.user.is_empty() {
                        None
                    } else {
                        Some(site.user.as_str())
                    };
                    let p_opt = if raw_pass.is_empty() {
                        None
                    } else {
                        Some(raw_pass.as_str())
                    };
                    let opts = site.to_connect_options().sanitized();
                    match crate::core::remote::FtpClient::new().and_then(|client| {
                        client
                            .connect_with_options(
                                &site.host,
                                site.port,
                                u_opt,
                                p_opt,
                                use_ssl,
                                opts,
                            )
                            .map(|_| ())
                    }) {
                        Ok(()) => {
                            let ms = t0.elapsed().as_millis().to_string();
                            let p_up = proto.to_uppercase();
                            crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("ftp.status.conn_ok"),
                                &[&ms, &p_up],
                            )
                        }
                        Err(e) => {
                            let first = e.lines().next().unwrap_or(&e);
                            let masked = crate::core::remote::mask_url_password(first);
                            crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("ftp.status.conn_fail_generic"),
                                &[&masked],
                            )
                        }
                    }
                }
            };
            let boxed = Box::new(SiteTestResultPayload {
                generation: gen,
                message: msg,
            });
            unsafe {
                let _ = PostMessageW(
                    Some(&HWND(hwnd_raw as *mut core::ffi::c_void)),
                    MSG_SITE_TEST_RESULT,
                    WPARAM(0),
                    LPARAM(Box::into_raw(boxed) as isize),
                );
            }
        });
    }

    fn pick_popup_option(&self, anchor: D2D_RECT_F, options: &[&str], current: usize) -> Option<usize> {
        if self.hwnd.is_invalid() || options.is_empty() {
            return None;
        }
        let mut menu = crate::ui::fluent_menu::FluentMenu::new();
        for (idx, label) in options.iter().enumerate() {
            menu = menu.item((idx + 1) as u32, *label).checked(idx == current);
        }
        let mut pt = POINT {
            x: theme::px(anchor.left, self.dpi),
            y: theme::px(anchor.bottom, self.dpi),
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        menu.show(self.hwnd, pt, self.is_dark(), self.dpi, self.reduced_motion)
            .and_then(|cmd| cmd.checked_sub(1).map(|i| i as usize))
    }



    fn start_remote_smb_scan(&mut self) {
        self.site_ws
            .smb_cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.site_ws.smb_cancel = std::sync::Arc::clone(&cancel);
        self.site_ws.smb_scanning = true;
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let hosts = crate::platform::smb_discovery::discover_smb_hosts_cancellable(
                std::time::Duration::from_secs(2),
                &cancel,
            );
            let ptr = Box::into_raw(Box::new(hosts));
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            unsafe {
                if PostMessageW(
                    hwnd,
                    crate::platform::smb_discovery::WM_SMB_DISCOVERY_DONE,
                    WPARAM(1),
                    LPARAM(ptr as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(ptr));
                }
            }
        });
        self.invalidate();
    }

    fn on_lan_events(&mut self) {
        use crate::net_transfer::engine::LanEvent;
        let events = self
            .lan_ws
            .service
            .as_ref()
            .map(|s| s.drain_events())
            .unwrap_or_default();
        if events.is_empty() {
            return;
        }
        for ev in events {
            match ev {
                LanEvent::NetworkStatus {
                    local_ips,
                    active_port,
                    firewall,
                } => {
                    self.lan_ws.local_ips = local_ips;
                    self.lan_ws.active_port = active_port;
                    self.lan_ws.firewall = firewall;
                }
                LanEvent::PeersUpdated(peers) => {
                    self.lan_ws.peers = peers;
                    if self.lan_ws.selected_peer < 0 && !self.lan_ws.peers.is_empty() {
                        self.lan_ws.selected_peer = 0;
                    }
                }
                LanEvent::IncomingOffer {
                    session_token,
                    sender_hostname,
                    sender_ip,
                    file_count,
                    total_bytes,
                    pin,
                    files,
                    receive_dir,
                    expires_in_secs,
                    payload_is_dir,
                } => {
                    self.lan_ws.incoming_offer = Some(LanIncomingOfferInfo {
                        session_token,
                        sender_hostname,
                        sender_ip,
                        file_count,
                        total_bytes,
                        pin,
                        files,
                        receive_dir,
                        expires_in_secs,
                        payload_is_dir,
                    });
                    if let Some(offer) = &self.lan_ws.incoming_offer {
                        let peer = offer.sender_hostname.clone();
                        let dir = offer.payload_is_dir;
                        let item = offer
                            .files
                            .first()
                            .map(|file| file.relative_path.clone())
                            .unwrap_or_default();
                        self.lan_ws.p2p_peer_name = peer;
                        self.lan_ws.p2p_payload_is_dir = dir;
                        self.lan_ws.p2p_current_item = item;
                        self.lan_ws.p2p_incoming = true;
                        self.lan_ws.p2p_live = false;
                        self.lan_ws.p2p_local_name =
                            crate::net_transfer::engine::local_hostname();
                    }
                    // Bring the receive decision to the front even if the window was minimized.
                    unsafe {
                        if IsIconic(self.hwnd).as_bool() {
                            let _ = ShowWindow(self.hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(self.hwnd);
                    }
                    self.open_fluent_modal(
                        crate::ui::renderer::FluentModalKind::LanIncomingOffer,
                    );
                }
                LanEvent::TransferPlan {
                    transfer_id,
                    direction,
                    files,
                    total_bytes,
                } => {
                    let _ = direction;
                    // A new transfer owns the page: a summary queued by a previous session must
                    // not pop up on top of it.
                    self.lan_ws.pending_received_dialog = None;
                    if let Some(index) = self.lan_ws.target_by_transfer.get(&transfer_id).copied() {
                        if let Some(row) = self.lan_ws.target_rows.get_mut(index) {
                            row.files_total = files.len() as u32;
                            row.total_bytes = total_bytes;
                            row.progress01 = 0.0;
                        }
                        self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                        self.lan_ws.transfer_active = true;
                        continue;
                    }
                    if self.lan_ws.multi_pending.is_empty() {
                        self.lan_ws.target_rows.clear();
                        self.lan_ws.target_by_transfer.clear();
                        self.lan_ws.p2p_live = true;
                        if self.lan_ws.p2p_peer_name.is_empty() {
                            self.lan_ws.p2p_peer_name =
                                crate::ui::i18n::t("lan.p2p.wan_peer").to_string();
                        }
                        if self.lan_ws.p2p_local_name.is_empty() {
                            self.lan_ws.p2p_local_name =
                                crate::net_transfer::engine::local_hostname();
                        }
                        if let Some(first) = files.first() {
                            self.lan_ws.p2p_current_item = first.relative_path.clone();
                        }
                    } else {
                        self.lan_ws.p2p_live = false;
                    }
                    self.start_motion(240);
                    self.lan_ws.active_transfer_id = transfer_id;
                    self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                    self.lan_ws.transfer_active = true;
                    self.lan_ws.completed_summary = None;
                    self.lan_ws.file_rows = files
                        .iter()
                        .map(|file| crate::ui::renderer::LanFileRow {
                            name: file.relative_path.clone(),
                            size_text: format_bytes_for_ui(file.size),
                            progress01: 0.0,
                            state: crate::ui::renderer::LanFileState::Waiting,
                        })
                        .collect();
                    let count_s = files.len().to_string();
                    let size_s = format_bytes_for_ui(total_bytes);
                    self.lan_ws.transfer_status_text = crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("lan.plan.summary"),
                        &[&count_s, &size_s],
                    );
                }
                LanEvent::FileProgress {
                    transfer_id,
                    direction,
                    file_id,
                    file_name,
                    file_bytes,
                    file_size,
                    files_completed,
                    files_failed,
                    bytes_per_sec,
                } => {
                    let _ = (direction, files_failed);
                    self.lan_ws.p2p_current_item = file_name.clone();
                    if let Some(index) = self.lan_ws.target_by_transfer.get(&transfer_id).copied() {
                        if let Some(row) = self.lan_ws.target_rows.get_mut(index) {
                            row.files_done = files_completed;
                            let (last_file, last_bytes) = self
                                .lan_ws
                                .target_file_state
                                .get(&index)
                                .copied()
                                .unwrap_or((file_id, 0));
                            let delta = if file_id != last_file {
                                file_bytes
                            } else {
                                file_bytes.saturating_sub(last_bytes)
                            };
                            row.bytes_done = row.bytes_done.saturating_add(delta);
                            row.bytes_per_sec = bytes_per_sec;
                            row.eta_seconds = if bytes_per_sec > 0.0
                                && row.total_bytes > row.bytes_done
                            {
                                ((row.total_bytes - row.bytes_done) as f64 / bytes_per_sec) as u64
                            } else {
                                0
                            };
                            row.progress01 = if row.total_bytes > 0 {
                                (row.bytes_done as f32 / row.total_bytes as f32).clamp(0.0, 1.0)
                            } else {
                                let current = if file_size > 0 {
                                    (file_bytes as f32 / file_size as f32).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                let total = row.files_total.max(1) as f32;
                                ((files_completed as f32 + current) / total).clamp(0.0, 1.0)
                            };
                            self.lan_ws
                                .target_file_state
                                .insert(index, (file_id, file_bytes));
                        }
                        self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                        self.lan_ws.transfer_active = true;
                        continue;
                    }
                    if self.lan_ws.active_transfer_id != 0
                        && transfer_id != self.lan_ws.active_transfer_id
                    {
                        continue;
                    }
                    self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                    self.lan_ws.transfer_active = true;
                    let index = self
                        .lan_ws
                        .file_rows
                        .iter()
                        .position(|row| row.name == file_name);
                    if let Some(index) = index {
                        for row in self.lan_ws.file_rows.iter_mut().take(index) {
                            if row.state != crate::ui::renderer::LanFileState::Failed {
                                row.state = crate::ui::renderer::LanFileState::Done;
                                row.progress01 = 1.0;
                            }
                        }
                        let row = &mut self.lan_ws.file_rows[index];
                        row.state = if file_bytes >= file_size && file_size > 0 {
                            crate::ui::renderer::LanFileState::Done
                        } else {
                            crate::ui::renderer::LanFileState::Transferring
                        };
                        row.progress01 = if file_size > 0 {
                            (file_bytes as f32 / file_size as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                    }
                    let _ = (file_id, files_completed);
                    self.lan_ws.transfer_speed_text =
                        format!("{:.1} MB/s", bytes_per_sec / (1024.0 * 1024.0));
                }
                LanEvent::TransferCompleted {
                    transfer_id,
                    direction,
                    summary,
                } => {
                    self.lan_ws.p2p_live = false;
                    if let Some(index) = self.lan_ws.target_by_transfer.get(&transfer_id).copied() {
                        if let Some(row) = self.lan_ws.target_rows.get_mut(index) {
                            row.progress01 = 1.0;
                            row.files_done = summary.files_ok as u32;
                            row.files_total = summary.files_total as u32;
                            row.failed = !summary.success;
                            row.bytes_done = summary.bytes;
                            row.total_bytes = summary.bytes;
                            row.bytes_per_sec = summary.avg_bps;
                            row.eta_seconds = 0;
                        }
                    }
                    let still_multi =
                        matches!(direction, crate::net_transfer::engine::TransferDirection::Send)
                            && self.lan_ws.multi_pending.remove(&transfer_id)
                            && !self.lan_ws.multi_pending.is_empty();
                    if !still_multi {
                    self.lan_ws.phase = if summary.success {
                        crate::ui::renderer::P2pPhase::Completed
                    } else {
                        crate::ui::renderer::P2pPhase::Error
                    };
                    self.lan_ws.transfer_active = false;
                    self.lan_ws.completed_summary = Some(
                        crate::ui::renderer::LanSummaryView {
                            success: summary.success,
                            files_text: format!(
                                "{} / {}",
                                summary.files_ok, summary.files_total
                            ),
                            bytes_text: format_bytes_for_ui(summary.bytes),
                            duration_text: format_duration_seconds(
                                summary.duration_ms / 1000,
                            ),
                            speed_text: format!(
                                "{:.1} MB/s",
                                summary.avg_bps / (1024.0 * 1024.0)
                            ),
                        },
                    );
                    if summary.success {
                        self.lan_ws.transfer_progress01 = 1.0;
                    }
                    }
                }
                LanEvent::TransferStarted {
                    title,
                    total_bytes,
                    resumed_bytes,
                } => {
                    self.lan_ws.transfer_active = true;
                    self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                    self.lan_ws.p2p_live = self.lan_ws.multi_pending.is_empty();
                    self.lan_ws.p2p_local_name =
                        crate::net_transfer::engine::local_hostname();
                    if self.lan_ws.p2p_peer_name.is_empty() {
                        self.lan_ws.p2p_peer_name = if self.lan_ws.incoming_offer.is_some() {
                            self.lan_ws
                                .incoming_offer
                                .as_ref()
                                .map(|offer| offer.sender_hostname.clone())
                                .unwrap_or_default()
                        } else {
                            crate::ui::i18n::t("lan.p2p.wan_peer").to_string()
                        };
                    }
                    if self.lan_ws.p2p_current_item.is_empty() {
                        self.lan_ws.p2p_current_item = title.clone();
                    }
                    self.lan_ws.sha256_verified = false;
                    self.lan_ws.has_resume_scpart = resumed_bytes > 0;
                    self.lan_ws.transfer_title = title;
                    self.lan_ws.transfer_progress01 = if total_bytes > 0 {
                        (resumed_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.lan_ws.transfer_status_text = if resumed_bytes > 0 {
                        let resumed_s = format_bytes_for_ui(resumed_bytes);
                        crate::ui::i18n::fill_template(
                            crate::ui::i18n::tf("lan.status.resumed"),
                            &[&resumed_s],
                        )
                    } else if self.settings.lan_transport_mode == "tcp" {
                        crate::ui::i18n::tf("lan.status.connecting_tcp").to_string()
                    } else {
                        crate::ui::i18n::tf("lan.status.connecting_udp").to_string()
                    };
                    self.start_motion(240);
                }
                LanEvent::TransferProgress {
                    bytes_transferred,
                    total_bytes,
                    bytes_per_sec,
                    eta_seconds,
                    current_file,
                } => {
                    self.lan_ws.transfer_active = true;
                    self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                    self.lan_ws.p2p_live = self.lan_ws.multi_pending.is_empty();
                    if !self.high_res_timer_active {
                        self.start_motion(240);
                    }
                    if !current_file.is_empty() {
                        self.lan_ws.p2p_current_item = current_file.clone();
                    }
                    self.lan_ws.transfer_progress01 = if total_bytes > 0 {
                        (bytes_transferred as f32 / total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let mb_s = bytes_per_sec / (1024.0 * 1024.0);
                    let mbps = (bytes_per_sec * 8.0) / 1_000_000.0;
                    self.lan_ws.transfer_speed_text = format!("{mb_s:.1} MB/s ({mbps:.0} Mbps)");
                    self.lan_ws.transfer_eta_text = format_eta(eta_seconds as f64);
                    self.lan_ws.transfer_status_text = format!(
                        "{} · {} / {}",
                        current_file,
                        format_bytes_for_ui(bytes_transferred),
                        format_bytes_for_ui(total_bytes)
                    );
                }
                LanEvent::TransferFinished {
                    transfer_id,
                    success,
                    sha256_verified,
                    message,
                } => {
                    self.lan_ws.p2p_live = false;
                    if let Some(index) = self.lan_ws.target_by_transfer.get(&transfer_id).copied() {
                        if let Some(row) = self.lan_ws.target_rows.get_mut(index) {
                            row.failed = !success;
                            row.eta_seconds = 0;
                            if success {
                                row.progress01 = 1.0;
                            }
                        }
                    }
                    let still_multi = self.lan_ws.multi_pending.remove(&transfer_id)
                        && !self.lan_ws.multi_pending.is_empty();
                    if still_multi {
                        if !success {
                            self.lan_ws.transfer_status_text = message.clone();
                        }
                    } else {
                        let any_failed = !success || self.lan_ws.target_rows.iter().any(|r| r.failed);
                        self.lan_ws.transfer_active = false;
                        self.lan_ws.phase = if !any_failed {
                            crate::ui::renderer::P2pPhase::Completed
                        } else {
                            crate::ui::renderer::P2pPhase::Error
                        };
                        self.lan_ws.sha256_verified = sha256_verified && !any_failed;
                        if !any_failed {
                            self.lan_ws.transfer_progress01 = 1.0;
                        }
                        self.lan_ws.transfer_title.clear();
                        self.lan_ws.transfer_eta_text.clear();
                        self.lan_ws.transfer_status_text = message.clone();
                        let notif_title = if !any_failed {
                            crate::ui::i18n::tf("lan.notif.done")
                        } else {
                            crate::ui::i18n::tf("lan.notif.failed")
                        };
                        let peer_name = self.lan_ws.p2p_peer_name.clone();
                        let item_name = if !self.lan_ws.p2p_current_item.is_empty() {
                            self.lan_ws.p2p_current_item.clone()
                        } else {
                            self.lan_ws
                                .file_rows
                                .first()
                                .map(|r| r.name.clone())
                                .unwrap_or_default()
                        };
                        let size_text = self
                            .lan_ws
                            .completed_summary
                            .as_ref()
                            .map(|s| s.bytes_text.clone())
                            .unwrap_or_default();
                        let incoming = self.lan_ws.p2p_incoming;
                        self.record_p2p_history(
                            false,
                            incoming,
                            &peer_name,
                            &item_name,
                            size_text,
                            !any_failed,
                            sha256_verified && !any_failed,
                        );
                        self.notify_transfer_complete(notif_title, &message, any_failed);
                        if incoming && !any_failed && !self.self_test_mode {
                            let recv_dir = self.lan_ws.receive_dir.clone();
                            let mut items = std::mem::take(&mut self.lan_ws.received_items);
                            if items.is_empty() && !item_name.is_empty() {
                                items.push(recv_dir.join(&item_name));
                            }
                            // One shared completion path for LAN and WAN (see the helper docs).
                            self.queue_p2p_received_dialog(recv_dir, items, sha256_verified);
                        }
                    }
                }
                LanEvent::ShareCodeEvent(event) => {
                    use crate::net_transfer::share_code::ShareCodeEvent as Ev;
                    // A completed LAN transfer owns the P2P page until the user starts a new
                    // one. Late share-code "waiting for a friend" beacons must not overwrite the
                    // Completed card with the waiting-for-code prompt (state-machine bug).
                    if self.lan_ws.phase == crate::ui::renderer::P2pPhase::Completed
                        && matches!(
                            event,
                            Ev::SenderWaitingForPeer
                                | Ev::SenderPeerConnected { .. }
                                | Ev::SenderWaitingForFiles
                        )
                    {
                        continue;
                    }
                    let is_error = event.is_error();
                    if let Ev::ClipboardReceived { payload } = &event {
                        self.clipboard_echo_guard.mark_remote_applied(payload);
                        let _ = crate::net_transfer::clipboard_portal::apply_clipboard_payload(
                            self.hwnd,
                            payload,
                        );
                    }
                    let text = share_event_text(&event);
                    crate::platform::console::log_event("P2P-SHARE", &text);
                    if let Ev::SenderTunnelReady { endpoint, share_code } = &event {
                        // The relay became ready after the initial code was shared: swap in the
                        // updated code so the dialog always copies a working tunnel endpoint.
                        self.modal_share_code = share_code.clone();
                        self.modal_share_copied = false;
                        self.modal_share_meta = format!(
                            "TCP · E2EE · WAN {}:{} · TUNNEL ✓",
                            endpoint.ip(),
                            endpoint.port()
                        );
                        if let Some(url) = self
                            .wan_share_sender
                            .as_ref()
                            .and_then(|h| h.browser_download_url())
                        {
                            self.modal_share_qr =
                                crate::net_transfer::http_fallback::encode_qr_code(&url).ok();
                        }
                    }
                    if matches!(event, Ev::Stopped | Ev::Failed { .. })
                        && self.wan_share_sender.is_none()
                    {
                        self.lan_ws.share_recv_active = false;
                    }
                    self.lan_ws.transfer_status_text = if is_error {
                        format!("⚠ {text}")
                    } else {
                        text.clone()
                    };
                    if self.modal_kind == crate::ui::renderer::FluentModalKind::ShareCodeShow
                        && self.wan_share_sender.is_some()
                        && !matches!(event, Ev::SenderWaitingForPeer)
                    {
                        // Keep the mapping/UPnP guidance visible; "waiting for a friend" is shown
                        // by the panel and would otherwise overwrite it immediately.
                        self.modal_share_status = text.clone();
                    }
                    match &event {
                        Ev::RelayStatus {
                            active_mode,
                            fallback_reason,
                            ..
                        } => {
                            if fallback_reason.is_some() {
                                self.lan_ws.relay_warning_text = format!("⚠ {text}");
                                self.modal_share_status = format!("⚠ {text}");
                                self.modal_share_meta = format!("TCP · E2EE · {active_mode}");
                            } else {
                                self.lan_ws.relay_warning_text = text.clone();
                            }
                        }
                        Ev::ConnectedWaitingForFiles {
                            peer_name,
                            active_mode,
                            ..
                        } => {
                            self.lan_ws.p2p_local_name =
                                crate::net_transfer::engine::local_hostname();
                            if !peer_name.is_empty() {
                                self.lan_ws.p2p_peer_name = peer_name.clone();
                            }
                            if !active_mode.is_empty() {
                                self.lan_ws.session_transport_mode = Some(active_mode.clone());
                            }
                        }
                        Ev::SenderPeerConnected {
                            peer_name,
                            peer_mode: _,
                        } => {
                            self.lan_ws.p2p_live = true;
                            self.lan_ws.p2p_incoming = false;
                            self.lan_ws.p2p_local_name =
                                crate::net_transfer::engine::local_hostname();
                            if !peer_name.is_empty() {
                                self.lan_ws.p2p_peer_name = peer_name.clone();
                            } else if self.lan_ws.p2p_peer_name.is_empty() {
                                self.lan_ws.p2p_peer_name =
                                    crate::ui::i18n::t("lan.p2p.wan_peer").to_string();
                            }
                            let queued = self.selected_lan_queued_paths();
                            self.lan_ws.p2p_payload_is_dir = queued.iter().any(|p| p.is_dir());
                            // Keep transfer_active = false while waiting for the user to drop/add
                            // files and click Send (or until actual bytes start flowing), so the
                            // drop target stays unlocked and no premature flying animation plays.
                            self.lan_ws.transfer_active = false;
                            self.lan_ws.phase = crate::ui::renderer::P2pPhase::WaitingForCode;
                            if self.lan_ws.queued_paths.is_empty() {
                                self.lan_peer_drop_page_open = true;
                                if self.modal_kind
                                    == crate::ui::renderer::FluentModalKind::ShareCodeShow
                                {
                                    self.close_fluent_modal();
                                }
                                self.navigate_to(TAB_LAN_TRANSFER);
                            }
                        }
                        Ev::SenderWaitingForFiles => {
                            self.lan_ws.transfer_active = false;
                        }
                        Ev::SenderWaitingForPeer | Ev::Stopped | Ev::Failed { .. } => {
                            self.lan_peer_drop_page_open = false;
                            if matches!(event, Ev::Stopped | Ev::Failed { .. }) {
                                let status_msg = self.lan_ws.transfer_status_text.clone();
                                self.lan_ws.reset_stopped(status_msg);
                            } else {
                                self.lan_ws.p2p_live = false;
                                self.lan_ws.transfer_active = false;
                                self.lan_ws.transfer_progress01 = 0.0;
                                self.lan_ws.transfer_title.clear();
                                self.lan_ws.transfer_speed_text.clear();
                                self.lan_ws.transfer_eta_text.clear();
                            }
                            self.update_workspace_edits_position();
                        }
                        Ev::SenderPeerDisconnected => {
                            // The remote stopped receiving / closed its window: leave the connected
                            // and live-transfer state, but keep hosting the share code for a
                            // reconnect (see `on_peer_disconnected`).
                            self.on_peer_disconnected();
                        }
                        Ev::SenderBatchFailed { .. } => {
                            // Stop the live panel immediately; the host session emits
                            // `SenderPeerDisconnected` next when the remote vanished mid-batch.
                            self.lan_peer_drop_page_open = false;
                            self.lan_ws.p2p_live = false;
                            self.lan_ws.transfer_active = false;
                            if matches!(
                                self.lan_ws.phase,
                                crate::ui::renderer::P2pPhase::Transferring
                            ) {
                                self.lan_ws.phase = crate::ui::renderer::P2pPhase::Error;
                            }
                            self.update_workspace_edits_position();
                        }
                        Ev::ReceivingFile { name, .. } => {
                            self.lan_ws.transfer_active = true;
                            self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                            self.lan_ws.p2p_current_item = name.clone();
                            if !name.is_empty() {
                                self.lan_ws.received_items.push(self.lan_ws.receive_dir.join(name));
                            }
                            self.lan_ws.p2p_live = true;
                            self.lan_ws.p2p_incoming = true;
                            if self.lan_ws.p2p_local_name.is_empty() {
                                self.lan_ws.p2p_local_name =
                                    crate::net_transfer::engine::local_hostname();
                            }
                            if self.lan_ws.p2p_peer_name.is_empty() {
                                self.lan_ws.p2p_peer_name =
                                    crate::ui::i18n::t("lan.p2p.wan_peer").to_string();
                            }
                            self.start_motion(240);
                        }
                        Ev::TransferProgress {
                            sending,
                            current_file,
                            bytes_transferred,
                            total_bytes,
                            bytes_per_sec,
                            eta_seconds,
                        } => {
                            self.lan_ws.transfer_active = true;
                            self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                            self.lan_ws.p2p_live = true;
                            self.lan_ws.p2p_incoming = !*sending;
                            if !self.high_res_timer_active {
                                self.start_motion(240);
                            }
                            if self.lan_ws.p2p_local_name.is_empty() {
                                self.lan_ws.p2p_local_name =
                                    crate::net_transfer::engine::local_hostname();
                            }
                            if self.lan_ws.p2p_peer_name.is_empty() {
                                self.lan_ws.p2p_peer_name =
                                    crate::ui::i18n::t("lan.p2p.wan_peer").to_string();
                            }
                            if !current_file.is_empty() {
                                if current_file.contains('/') || current_file.contains('\\') {
                                    self.lan_ws.p2p_payload_is_dir = true;
                                }
                                self.lan_ws.p2p_current_item = current_file.clone();
                            }
                            self.lan_ws.transfer_title = crate::ui::i18n::tf(if *sending {
                                "lan.status.sending_wan"
                            } else {
                                "lan.status.receiving_wan"
                            })
                            .to_string();
                            self.lan_ws.transfer_progress01 = if *total_bytes > 0 {
                                (*bytes_transferred as f32 / *total_bytes as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let bps_f = *bytes_per_sec as f64;
                            let mb_s = bps_f / (1024.0 * 1024.0);
                            let mbps = (bps_f * 8.0) / 1_000_000.0;
                            self.lan_ws.transfer_speed_text =
                                format!("{mb_s:.1} MB/s ({mbps:.0} Mbps)");
                            self.lan_ws.transfer_eta_text = format_eta(*eta_seconds as f64);
                        }
                        Ev::BatchDone { .. } | Ev::SenderBatchDone { .. } => {
                            self.lan_ws.p2p_live = false;
                            self.lan_ws.transfer_progress01 = 1.0;
                            self.lan_ws.transfer_eta_text.clear();
                        }
                        _ => {}
                    }
                    match &event {
                        Ev::BatchDone { bytes } => {
                            self.lan_ws.phase = crate::ui::renderer::P2pPhase::Completed;
                            self.lan_ws.transfer_active = false;
                            let bytes_text = format_bytes_for_ui(*bytes);
                            self.lan_ws.completed_summary = Some(
                                crate::ui::renderer::LanSummaryView {
                                    success: true,
                                    files_text: String::new(),
                                    bytes_text: bytes_text.clone(),
                                    duration_text: String::new(),
                                    speed_text: String::new(),
                                },
                            );
                            let peer = self.lan_ws.p2p_peer_name.clone();
                            let item = self.lan_ws.p2p_current_item.clone();
                            self.record_p2p_history(true, true, &peer, &item, bytes_text, true, true);
                            let body = fill_template(
                                crate::ui::i18n::t("share.status.batch_done"),
                                &[format_bytes_for_ui(*bytes)],
                            );
                            self.notify_transfer_complete("SuperCopy", &body, false);
                            if !self.self_test_mode {
                                let recv_dir = self.lan_ws.receive_dir.clone();
                                let mut items = std::mem::take(&mut self.lan_ws.received_items);
                                if items.is_empty() && !item.is_empty() {
                                    items.push(recv_dir.join(&item));
                                }
                                // One shared completion path for LAN and WAN (see the helper docs).
                                self.queue_p2p_received_dialog(recv_dir, items, true);
                            }
                        }
                        Ev::SenderBatchDone { bytes } => {
                            self.lan_ws.phase = crate::ui::renderer::P2pPhase::Completed;
                            self.lan_ws.transfer_active = false;
                            let bytes_text = format_bytes_for_ui(*bytes);
                            self.lan_ws.completed_summary = Some(
                                crate::ui::renderer::LanSummaryView {
                                    success: true,
                                    files_text: String::new(),
                                    bytes_text: bytes_text.clone(),
                                    duration_text: String::new(),
                                    speed_text: String::new(),
                                },
                            );
                            let peer = self.lan_ws.p2p_peer_name.clone();
                            let item = self.lan_ws.p2p_current_item.clone();
                            self.record_p2p_history(true, false, &peer, &item, bytes_text, true, true);
                            let body = fill_template(
                                crate::ui::i18n::t("share.status.sender_batch_done"),
                                &[format_bytes_for_ui(*bytes)],
                            );
                            self.notify_transfer_complete("SuperCopy", &body, false);
                        }
                        Ev::SenderBatchFailed { .. } => {
                            let peer = self.lan_ws.p2p_peer_name.clone();
                            let item = self.lan_ws.p2p_current_item.clone();
                            self.record_p2p_history(
                                true,
                                false,
                                &peer,
                                &item,
                                String::new(),
                                false,
                                false,
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        self.invalidate();
    }



    fn selected_lan_queued_paths(&self) -> Vec<std::path::PathBuf> {
        self.lan_ws
            .queued_paths
            .iter()
            .filter(|p| !self.lan_ws.queued_excluded.contains(*p))
            .cloned()
            .collect()
    }

    fn start_lan_send(&mut self) {
        use crate::net_transfer::discovery::{parse_manual_peer_endpoint, DEFAULT_LAN_PORT};

        if self.lan_ws.transfer_active {
            return;
        }
        let manual_txt = Self::get_child_edit_text(self.lan_ws.manual_ip_edit);
        let trimmed = manual_txt.trim();

        // 1. Serverless Share Code Receive mode: user pasted a `COPY-XXXX-...` share code.
        //    Both entry points share the same persistent, status-reporting receive session.
        if trimmed.to_ascii_uppercase().starts_with("COPY-") {
            let code = trimmed.to_string();
            self.start_persistent_receive_share_code(code);
            return;
        }

        let selected_paths = self.selected_lan_queued_paths();
        if selected_paths.is_empty() {
            self.lan_ws.transfer_status_text =
                crate::ui::i18n::tf("lan.hint.add_files_first").to_string();
            self.invalidate();
            return;
        }

        let payload_is_dir = selected_paths.iter().any(|path| path.is_dir());
        let first_item_name = selected_paths
            .first()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let selected_peer_name = if !trimmed.is_empty() {
            trimmed.to_string()
        } else if self.lan_ws.selected_peer >= 0
            && (self.lan_ws.selected_peer as usize) < self.lan_ws.peers.len()
        {
            self.lan_ws.peers[self.lan_ws.selected_peer as usize]
                .hostname
                .clone()
        } else {
            String::new()
        };
        let local_name = crate::net_transfer::engine::local_hostname();

        // 2. Direct IP:Port or discovered peer(s)
        if trimmed.is_empty() && !self.lan_ws.checked_peers.is_empty() {
            let targets: Vec<std::net::SocketAddrV4> = self
                .lan_ws
                .peers
                .iter()
                .map(|p| std::net::SocketAddrV4::new(p.ip, p.tcp_port))
                .filter(|addr| self.lan_ws.checked_peers.contains(addr))
                .collect();
            if !targets.is_empty() {
                if let Some(ref svc) = self.lan_ws.service {
                    let started = svc.send_files_to_peers(&targets, selected_paths.clone());
                    self.lan_ws.target_rows = started
                        .iter()
                        .map(|(addr, _)| crate::ui::renderer::LanTargetProgress {
                            label: addr.to_string(),
                            progress01: 0.0,
                            files_done: 0,
                            files_total: 0,
                            failed: false,
                            bytes_done: 0,
                            total_bytes: 0,
                            bytes_per_sec: 0.0,
                            eta_seconds: 0,
                        })
                        .collect();
                    self.lan_ws.target_file_state.clear();
                    self.lan_ws.target_by_transfer = started
                        .iter()
                        .enumerate()
                        .map(|(index, (_, id))| (*id, index))
                        .collect();
                    self.lan_ws.multi_pending =
                        started.iter().map(|(_, id)| *id).collect();
                    self.lan_ws.active_transfer_id =
                        started.first().map(|(_, id)| *id).unwrap_or(0);
                }
                self.lan_ws.transfer_active = true;
                self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
                self.lan_ws.p2p_live = false;
                self.lan_ws.p2p_local_name = local_name.clone();
                self.lan_ws.p2p_peer_name = format!("{} PCs", targets.len());
                self.lan_ws.p2p_payload_is_dir = payload_is_dir;
                self.lan_ws.p2p_current_item = first_item_name.clone();
                self.lan_ws.p2p_incoming = false;
                self.lan_ws.transfer_title = fill_template(
                    crate::ui::i18n::t("lan.multi.sending"),
                    &[targets.len().to_string()],
                );
                self.lan_ws.transfer_status_text = self.lan_ws.transfer_title.clone();
                self.invalidate();
                return;
            }
        }

        let target = if !trimmed.is_empty() {
            match parse_manual_peer_endpoint(trimmed, DEFAULT_LAN_PORT) {
                Ok(addr) => {
                    if crate::net_transfer::discovery::is_public_ipv4(*addr.ip()) {
                        self.lan_ws.transfer_status_text = fill_template(
                            crate::ui::i18n::t("lan.manual.wan_hint"),
                            &[addr.port().to_string()],
                        );
                        self.invalidate();
                    }
                    Some(addr)
                }
                Err(e) => {
                    self.lan_ws.transfer_status_text = e;
                    self.invalidate();
                    return;
                }
            }
        } else if self.lan_ws.selected_peer >= 0
            && (self.lan_ws.selected_peer as usize) < self.lan_ws.peers.len()
        {
            let p = &self.lan_ws.peers[self.lan_ws.selected_peer as usize];
            Some(std::net::SocketAddrV4::new(p.ip, p.tcp_port))
        } else {
            None
        };

        if let Some(target_addr) = target {
            self.lan_ws.target_rows.clear();
            self.lan_ws.target_by_transfer.clear();
            self.lan_ws.multi_pending.clear();
            self.lan_ws.p2p_live = false;
            self.lan_ws.p2p_local_name = local_name;
            self.lan_ws.p2p_peer_name = selected_peer_name;
            self.lan_ws.p2p_payload_is_dir = payload_is_dir;
            self.lan_ws.p2p_current_item = first_item_name;
            self.lan_ws.p2p_incoming = false;
            if let Some(ref svc) = self.lan_ws.service {
                svc.send_files_to_peer(target_addr, selected_paths.clone());
            }
            return;
        }

        // 3. If a persistent WAN share session is active, push this batch to the paired friend;
        //    otherwise prompt user to select a LAN device or click "Share Code (WAN)".
        if let Some(code) = self.wan_share_sender.as_ref().and_then(|handle| {
            handle
                .enqueue_batch(selected_paths.clone())
                .ok()
                .map(|_| handle.share_code())
        }) {
            self.lan_ws.p2p_live = true;
            self.lan_ws.transfer_active = true;
            self.lan_ws.phase = crate::ui::renderer::P2pPhase::Transferring;
            self.lan_ws.p2p_local_name = local_name;
            self.lan_ws.p2p_peer_name = crate::ui::i18n::t("lan.p2p.wan_peer").to_string();
            self.lan_ws.p2p_payload_is_dir = payload_is_dir;
            self.lan_ws.p2p_current_item = first_item_name;
            self.lan_ws.p2p_incoming = false;
            self.start_motion(240);
            self.lan_ws.transfer_status_text = crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("lan.status.batch_enqueued"),
                &[&code],
            );
            self.invalidate();
            return;
        }
        self.lan_ws.transfer_status_text =
            crate::ui::i18n::tf("lan.hint.select_peer_or_wan").to_string();
        self.invalidate();
    }

    fn show_about(&mut self) {
        self.hide_tooltip();
        if self.self_test_mode || self.hwnd.is_invalid() {
            return;
        }
        let ver = crate::platform::updater::Updater::get_current_version();
        let build_date = option_env!("SUPERCOPY_BUILD_DATE").unwrap_or("2026");
        let edition = if self.is_pro() {
            "SuperCopy Pro (Activated)"
        } else {
            "SuperCopy Standard (Free)"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "Windows ARM64 (Direct2D / DirectX GPU)"
        } else {
            "Windows x64 (Direct2D / DirectX GPU)"
        };
        let license = if self.is_pro() {
            "Licensed to this PC (Hardware Locked)".to_string()
        } else {
            "Free Personal License".to_string()
        };
        self.modal_about_specs = vec![
            ("Version".to_string(), format!("{ver} (Build {build_date})")),
            ("Edition".to_string(), edition.to_string()),
            ("Architecture".to_string(), arch.to_string()),
            ("Engine".to_string(), "Native Rust Win32 · FTPS / SFTP / WebDAV / NFS / P2P RUDP".to_string()),
            ("License".to_string(), license),
        ];
        self.modal_about_copied = false;
        self.open_fluent_modal(crate::ui::renderer::FluentModalKind::About);
    }

    /// Flashes the Windows taskbar button when a transfer completes while SuperCopy is not focused.
    fn flash_taskbar_on_complete(&self) {
        if self.hwnd.is_invalid() || self.self_test_mode {
            return;
        }
        use windows::Win32::UI::WindowsAndMessaging::{
            FlashWindowEx, FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG,
        };
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: self.hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 5,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }

    /// Unified completion notification for ALL transfers (local, remote, LAN P2P, WAN Share Code):
    /// flashes taskbar icon, shows Windows native system notification, and plays optional sound.
    fn notify_transfer_complete(&mut self, title: &str, body: &str, is_warning: bool) {
        if self.self_test_mode {
            return;
        }
        if self.settings.show_notifications {
            self.flash_taskbar_on_complete();
            if !self.tray.is_added() && !self.hwnd.is_invalid() && !self.app_icon.is_invalid() {
                self.tray_available = self.tray.add(self.hwnd, self.app_icon, "SuperCopy");
            }
            if self.tray.is_added() {
                let toast_shown = crate::platform::toast::show_toast(title, body);
                if !toast_shown {
                    let _ = self.tray.show_balloon(title, body, is_warning);
                }
            }
        }
        if self.settings.play_sounds {
            play_ui_sound(is_warning);
        }
    }

    fn open_fluent_modal(&mut self, kind: crate::ui::renderer::FluentModalKind) {
        self.modal_kind = kind;
        self.modal_anim_t = if self.reduced_motion { 1.0 } else { 0.0 };
        // Hide ALL visible direct native Win32 child HWNDs so none can ever bleed through Direct2D modals!
        if self.modal_hidden_children.is_empty() && !self.hwnd.is_invalid() {
            unsafe extern "system" fn collect_visible_children(child: HWND, lparam: LPARAM) -> BOOL {
                let data = &mut *(lparam.0 as *mut (HWND, Vec<HWND>));
                if let Ok(p) = GetParent(child) {
                    if p == data.0 && IsWindowVisible(child).as_bool() {
                        let _ = ShowWindow(child, SW_HIDE);
                        data.1.push(child);
                    }
                }
                BOOL(1)
            }
            let mut pack: (HWND, Vec<HWND>) = (self.hwnd, Vec::new());
            unsafe {
                let _ = EnumChildWindows(
                    self.hwnd,
                    Some(collect_visible_children),
                    LPARAM(&mut pack as *mut _ as isize),
                );
            }
            self.modal_hidden_children = pack.1;
        }
        self.start_motion(200);
        self.invalidate();
    }

    fn close_fluent_modal(&mut self) {
        if self.modal_kind == crate::ui::renderer::FluentModalKind::None {
            return;
        }
        self.modal_kind = crate::ui::renderer::FluentModalKind::None;
        self.modal_focused_btn = 0;
        let to_restore = std::mem::take(&mut self.modal_hidden_children);
        unsafe {
            for child in to_restore {
                if !child.is_invalid() && IsWindow(child).as_bool() {
                    let _ = ShowWindow(child, SW_SHOW);
                    let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
                        child,
                        None,
                        None,
                        windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                            | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN
                            | windows::Win32::Graphics::Gdi::RDW_UPDATENOW,
                    );
                }
            }
            let _ = SetFocus(self.hwnd);
        }
        self.update_edit_position();
        self.update_search_edit_position();
        self.update_workspace_edits_position();
        self.invalidate();
    }

    fn start_wan_share_code_modal(&mut self) {
        use crate::net_transfer::udp_transport::LanTransferConfig;
        use crate::ui::i18n::t;

        if self.wan_session_pending {
            return;
        }
        // If already hosting a persistent WAN share session, clicking the "Stop Sharing" button
        // stops the active share cleanly and resets all P2P progress/speed state.
        if let Some(h) = self.wan_share_sender.take() {
            h.stop();
            self.lan_ws.reset_stopped(t("share.status.stopped").to_string());
            self.invalidate();
            return;
        }

        let cfg = LanTransferConfig::from_settings(&self.settings);
        let share_code_port = self.settings.lan_share_code_port;
        let relay_transport_mode = if self.settings.lan_relay_mode.eq_ignore_ascii_case("cloudflare")
        {
            crate::net_transfer::share_code::ShareTransportMode::CloudflareTcp
        } else {
            crate::net_transfer::share_code::ShareTransportMode::Tcp
        };
        let relay_bore_server = {
            let trimmed = self.settings.lan_relay_server.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        let queued_paths = self.selected_lan_queued_paths();
        self.wan_session_pending = true;
        self.lan_ws.transfer_status_text = t("share.status.preparing").to_string();
        self.invalidate();
        let sink = self.lan_ws.service.as_ref().map(|s| s.event_sink());
        let hwnd_raw = self.hwnd.0 as isize;
        // NAT + tunnel discovery can take seconds: never block the UI thread on it.
        std::thread::spawn(move || {
            let status_sink = sink.clone();
            let result =
                crate::net_transfer::share_code::start_wan_persistent_share_sender_with_relay(
                    relay_transport_mode,
                    relay_bore_server,
                    queued_paths,
                    cfg,
                    share_code_port,
                    move |event| match &status_sink {
                        Some(sink) => sink.share_code_event(event),
                        None => crate::platform::console::log_event("P2P-WAN", &format!("{event:?}")),
                    },
                );
            let payload = Box::new(WanSessionStartResult {
                result,
                share_code_port,
            });
            let _ = unsafe {
                PostMessageW(
                    HWND(hwnd_raw as *mut core::ffi::c_void),
                    MSG_WAN_SESSION_READY,
                    WPARAM(0),
                    LPARAM(Box::into_raw(payload) as isize),
                )
            };
        });
    }

    fn on_wan_session_ready(&mut self, lparam: LPARAM) {
        use crate::ui::i18n::t;

        self.wan_session_pending = false;
        if lparam.0 == 0 {
            return;
        }
        let payload = *unsafe { Box::from_raw(lparam.0 as *mut WanSessionStartResult) };
        match payload.result {
            Ok(handle) => self.present_wan_share_session(handle),
            Err(error) => {
                self.lan_ws.transfer_status_text = fill_template(
                    t("share.status.port_busy"),
                    &[payload.share_code_port.to_string(), error],
                );
                self.invalidate();
            }
        }
    }

    fn present_wan_share_session(
        &mut self,
        handle: crate::net_transfer::share_code::WanShareSenderHandle,
    ) {
        use crate::net_transfer::discovery::MappingMethod;
        use crate::ui::i18n::t;

        let code = handle.share_code();
        let method_label = match handle.nat.method {
            Some(method) => format!("{} ✓", method.label()),
            None => crate::ui::i18n::tf("lan.wan.unmapped").to_string(),
        };
        let wan_port = handle.wan_port.unwrap_or(handle.port);
        let wan_ip = handle.wan_ip;
        let wan_port_s = wan_port.to_string();
        let mut meta = match wan_ip {
            Some(ip) => format!("TCP · WAN {ip}:{wan_port} · {method_label}"),
            None => crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("lan.wan.meta_no_ip"),
                &[&wan_port_s, &method_label],
            ),
        };
        if handle.nat.cgnat {
            meta.push_str(" · CGNAT");
        }
        self.modal_share_code = code.clone();
        self.modal_share_meta = meta;
        let lan_ip = handle
            .nat
            .lan_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "?".to_string());
        let wan_text = wan_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "?".to_string());
        let mut status = match handle.nat.method {
            Some(MappingMethod::Tunnel) => fill_template(
                t("share.status.sender_tunnel_active"),
                &[wan_text, wan_port.to_string()],
            ),
            Some(MappingMethod::Stun) => fill_template(
                t("share.status.sender_stun_candidate"),
                &[wan_text, wan_port.to_string()],
            ),
            _ if handle.nat.cgnat => t("share.status.sender_cgnat").to_string(),
            _ if handle.nat.mapped && handle.nat.mapping_verified => {
                t("share.status.sender_waiting").to_string()
            }
            _ if handle.nat.mapped => fill_template(
                t("share.status.sender_mapping_unverified"),
                &[wan_port.to_string(), lan_ip.clone(), handle.port.to_string()],
            ),
            _ => fill_template(
                t("share.status.sender_mapping_failed"),
                &[wan_port.to_string(), lan_ip, handle.port.to_string()],
            ),
        };
        // Windows Firewall must allow the fixed port too (custom ports outside the
        // pre-authorized 53318-53350 range are not covered until the user clicks Fix).
        let firewall =
            crate::net_transfer::firewall::check_inbound_firewall_status_for_port(handle.port);
        if !firewall.allowed {
            status.push(' ');
            status.push_str(&fill_template(
                t("share.status.firewall_blocked"),
                &[handle.port.to_string()],
            ));
        }
        self.modal_share_status = status;
        self.modal_share_copied = false;
        self.modal_share_qr = handle
            .browser_download_url()
            .and_then(|url| crate::net_transfer::http_fallback::encode_qr_code(&url).ok());
        handle.set_skip_build_caches(self.modal_share_skip_cache);
        self.lan_ws.transfer_status_text = crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("lan.wan.opened"),
            &[&code],
        );
        self.wan_share_sender = Some(handle);
        if !self.lan_ws.transfer_active {
            self.lan_ws.phase = crate::ui::renderer::P2pPhase::WaitingForCode;
            self.lan_ws.completed_summary = None;
            self.lan_ws.file_rows.clear();
        }
        self.open_fluent_modal(crate::ui::renderer::FluentModalKind::ShareCodeShow);
    }


    /// Checks the Windows clipboard for a valid `COPY-XXXX-...` share code (ignoring our own
    /// active share code and previously offered codes). When `open_modal_if_found` is `true`,
    /// opens the Fluent Share Code Enter modal pre-filled so the user can connect in one click.
    fn try_sniff_clipboard_share_code(&mut self, open_modal_if_found: bool) {
        use crate::net_transfer::share_code::detect_share_code_in_text;
        use crate::ui::renderer::FluentModalKind;
        if open_modal_if_found
            && (self.modal_kind != FluentModalKind::None
                || self.onboarding_open
                || self.lan_ws.share_recv_active
                || self.lan_ws.transfer_active)
        {
            return;
        }
        let Some(clip) = read_text_from_clipboard(self.hwnd) else {
            return;
        };
        let Some(code) = detect_share_code_in_text(&clip) else {
            return;
        };
        // Never self-prompt for the share code we are currently hosting ourselves.
        if !self.modal_share_code.is_empty() && self.modal_share_code.eq_ignore_ascii_case(&code) {
            return;
        }
        if open_modal_if_found {
            if self.last_sniffed_share_code.eq_ignore_ascii_case(&code) {
                return;
            }
            self.last_sniffed_share_code = code.clone();
            self.modal_input_text = code;
            self.modal_input_error.clear();
            self.open_fluent_modal(FluentModalKind::ShareCodeEnter);
        } else {
            self.last_sniffed_share_code = code.clone();
            self.modal_input_text = code;
        }
    }

    fn toggle_clipboard_portal_sync(&mut self, enabled: bool) {
        self.modal_share_clipboard_sync = enabled;
        if enabled && !self.clipboard_listener_active {
            self.clipboard_listener_active =
                crate::net_transfer::clipboard_portal::register_clipboard_listener(self.hwnd);
        } else if !enabled && self.clipboard_listener_active {
            crate::net_transfer::clipboard_portal::unregister_clipboard_listener(self.hwnd);
            self.clipboard_listener_active = false;
        }
    }

    fn push_local_clipboard_to_wan_peer(&mut self, manual_trigger: bool) {
        let has_sender = self
            .wan_share_sender
            .as_ref()
            .map(|h| h.is_e2ee())
            .unwrap_or(false);
        let has_recv = self.wan_share_recv_clip_tx.is_some();
        if !has_sender && !has_recv {
            return;
        }
        let Ok(Some(payload)) =
            crate::net_transfer::clipboard_portal::capture_clipboard_payload(self.hwnd)
        else {
            return;
        };
        if !manual_trigger && !self.clipboard_echo_guard.should_send_local(&payload) {
            return;
        }
        if has_sender {
            if let Some(h) = &self.wan_share_sender {
                let _ = h.send_clipboard(payload.clone());
            }
        }
        if let Some(tx) = &self.wan_share_recv_clip_tx {
            if tx.send(payload).is_err() {
                self.wan_share_recv_clip_tx = None;
            }
        }
    }

    fn start_persistent_receive_share_code(&mut self, code: String) {
        use crate::net_transfer::share_code::{
            decode_share_code, receive_via_share_code_persistent_with_clipboard,
        };
        use crate::net_transfer::udp_transport::LanTransferConfig;
        use crate::ui::i18n::t;

        let trimmed = code.trim().to_string();
        if trimmed.is_empty() {
            self.modal_input_error = fill_template(
                t("share.status.invalid_code"),
                &["COPY-XXXX-XXXX-…".to_string()],
            );
            self.invalidate();
            return;
        }
        // Validate before touching any socket: a typo must produce an inline error, not a
        // never-ending "connecting" state.
        let payload = match decode_share_code(&trimmed) {
            Ok(payload) => payload,
            Err(e) => {
                let message = fill_template(t("share.status.invalid_code"), &[e]);
                self.modal_input_error = message.clone();
                self.lan_ws.transfer_status_text = message;
                self.invalidate();
                return;
            }
        };
        self.modal_input_error.clear();

        if let Some(prev) = self.wan_share_recv_cancel.take() {
            prev.store(true, Ordering::SeqCst);
        }
        let dest_dir = self
            .lan_ws
            .service
            .as_ref()
            .map(|s| s.receive_dir())
            .unwrap_or_else(crate::net_transfer::engine::default_lan_receive_dir);
        let has_public = payload
            .endpoints
            .iter()
            .any(|ep| crate::net_transfer::discovery::is_public_ipv4(*ep.ip()));
        let cfg = LanTransferConfig::from_settings(&self.settings);
        let cancel = Arc::new(AtomicBool::new(false));
        let (clip_tx, clip_rx) = std::sync::mpsc::channel();
        self.wan_share_recv_cancel = Some(Arc::clone(&cancel));
        self.wan_share_recv_clip_tx = Some(clip_tx);
        self.lan_ws.share_recv_active = true;
        self.lan_ws.transfer_status_text = if has_public {
            fill_template(t("share.status.connecting"), &["1".to_string()])
        } else {
            t("share.status.wan_only_private").to_string()
        };
        self.close_fluent_modal();
        if self.fluent_sidebar_tab != TAB_LAN_TRANSFER {
            self.navigate_to(TAB_LAN_TRANSFER);
        }
        self.invalidate();

        let sink = self.lan_ws.service.as_ref().map(|s| s.event_sink());
        std::thread::spawn(move || {
            let result = receive_via_share_code_persistent_with_clipboard(
                &trimmed,
                &dest_dir,
                cfg,
                cancel,
                Some(clip_rx),
                move |event| {
                    match &sink {
                        Some(sink) => sink.share_code_event(event),
                        None => {
                            crate::platform::console::log_event("P2P-SHARE", &format!("{event:?}"))
                        }
                    }
                },
            );
            if let Err(e) = result {
                crate::platform::console::log_event("P2P-SHARE-ERROR", &e);
            }
        });
    }

    fn on_modal_char(&mut self, ch_code: u32) {
        use crate::ui::renderer::FluentModalKind;
        if self.modal_kind == FluentModalKind::ShareCodeEnter {
            self.modal_input_error.clear();
        }
        if ch_code == 8 {
            // Backspace
            self.modal_input_text.pop();
            if self.modal_kind == FluentModalKind::SpeedLimit {
                self.modal_speed_mb = self.modal_input_text.parse::<u32>().unwrap_or(0);
            }
            self.invalidate();
            return;
        }
        if ch_code == 22 {
            // Ctrl+V paste
            if let Some(clip) = read_text_from_clipboard(self.hwnd) {
                self.modal_input_text = clip.trim().to_string();
                if self.modal_kind == FluentModalKind::SpeedLimit {
                    self.modal_speed_mb = self.modal_input_text.parse::<u32>().unwrap_or(0);
                }
                self.invalidate();
            }
            return;
        }
        if let Some(ch) = char::from_u32(ch_code) {
            if ch.is_control() {
                return;
            }
            match self.modal_kind {
                FluentModalKind::ShareCodeEnter => {
                    if self.modal_input_text.len() < 80 {
                        self.modal_input_text.push(ch.to_ascii_uppercase());
                        self.invalidate();
                    }
                }
                FluentModalKind::SpeedLimit => {
                    if ch.is_ascii_digit() && self.modal_input_text.len() < 5 {
                        self.modal_input_text.push(ch);
                        self.modal_speed_mb = self.modal_input_text.parse::<u32>().unwrap_or(0);
                        self.invalidate();
                    }
                }
                _ => {}
            }
        }
    }

    fn on_modal_key_down(&mut self, key: u32) {
        use crate::ui::renderer::FluentModalKind;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
        let btn_count: usize = match self.modal_kind {
            FluentModalKind::SpeedLimit => 8, // 0=Apply, 1=Cancel, 2..7=6 presets
            FluentModalKind::ShareCodeShow | FluentModalKind::LanIncomingOffer => 3,
            FluentModalKind::ShareCodeEnter | FluentModalKind::ConfirmTransfer => 2,
            FluentModalKind::About => 2, // 0=Copy Specs, 1=OK
            FluentModalKind::None => 0,
        };
        match key {
            VK_ESCAPE_VALUE => self.close_fluent_modal(),
            VK_TAB_VALUE | VK_RIGHT_VALUE | VK_DOWN_VALUE if btn_count > 1 => {
                self.focus_visible = true;
                if key == VK_TAB_VALUE && shift {
                    self.modal_focused_btn = (self.modal_focused_btn + btn_count - 1) % btn_count;
                } else {
                    self.modal_focused_btn = (self.modal_focused_btn + 1) % btn_count;
                }
                self.invalidate();
            }
            VK_LEFT_VALUE | VK_UP_VALUE if btn_count > 1 => {
                self.focus_visible = true;
                self.modal_focused_btn = (self.modal_focused_btn + btn_count - 1) % btn_count;
                self.invalidate();
            }
            VK_RETURN_VALUE | VK_SPACE_VALUE => match self.modal_kind {
                FluentModalKind::ShareCodeEnter => {
                    if self.modal_focused_btn == 1 {
                        self.close_fluent_modal();
                    } else {
                        let code = self.modal_input_text.clone();
                        self.start_persistent_receive_share_code(code);
                    }
                }
                FluentModalKind::SpeedLimit => {
                    let preset_vals: [u32; 6] = [0, 10, 25, 50, 100, 250];
                    if (2..8).contains(&self.modal_focused_btn) {
                        let val = preset_vals[self.modal_focused_btn - 2];
                        self.modal_speed_mb = val;
                        self.modal_input_text =
                            if val == 0 { String::new() } else { val.to_string() };
                        self.invalidate();
                    } else if self.modal_focused_btn == 1 {
                        self.close_fluent_modal();
                    } else {
                        self.apply_speed_limit_mb(self.modal_speed_mb);
                        self.close_fluent_modal();
                    }
                }
                FluentModalKind::About => {
                    if self.modal_focused_btn == 0 {
                        let text = self
                            .modal_about_specs
                            .iter()
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect::<Vec<_>>()
                            .join("\r\n");
                        copy_text_to_clipboard(self.hwnd, &text);
                        self.modal_about_copied = true;
                        self.invalidate();
                    } else {
                        self.close_fluent_modal();
                    }
                }
                FluentModalKind::ShareCodeShow => match self.modal_focused_btn {
                    0 => {
                        copy_text_to_clipboard(self.hwnd, &self.modal_share_code);
                        self.modal_share_copied = true;
                        self.invalidate();
                    }
                    2 => {
                        if let Some(h) = self.wan_share_sender.take() {
                            h.stop();
                        }
                        self.close_fluent_modal();
                    }
                    _ => self.close_fluent_modal(),
                },
                FluentModalKind::LanIncomingOffer => {
                    let decision = match self.modal_focused_btn {
                        0 => crate::net_transfer::engine::OfferDecision::Accept,
                        2 => crate::net_transfer::engine::OfferDecision::AcceptAndTrust,
                        _ => crate::net_transfer::engine::OfferDecision::Decline,
                    };
                    if let Some(offer) = self.lan_ws.incoming_offer.take() {
                        if let Some(service) = &self.lan_ws.service {
                            service.respond_to_offer(offer.session_token, decision);
                        }
                    }
                    self.close_fluent_modal();
                }
                FluentModalKind::ConfirmTransfer => {
                    if self.modal_focused_btn == 1 {
                        self.pending_confirm_kind = None;
                        self.close_fluent_modal();
                    } else if let Some(kind) = self.pending_confirm_kind.take() {
                        self.confirmed_in_app = true;
                        self.close_fluent_modal();
                        self.start_operation(kind);
                        self.confirmed_in_app = false;
                    }
                }
                FluentModalKind::None => {}
            },
            _ => {}
        }
    }

    fn apply_speed_limit_mb(&mut self, mb_per_sec: u32) {
        let bps = (mb_per_sec as u64).saturating_mul(1024 * 1024);
        self.settings.speed_limit_bytes_per_sec = bps;
        self.options.speed_limit_bytes_per_sec = bps;
        if let Some(ref engine) = self.engine {
            engine.set_speed_limit(bps);
        }
        if !self.self_test_mode {
            let _ = self.settings.save();
        }
        self.invalidate();
    }

    fn on_modal_click(&mut self, x: f32, y: f32) {
        use crate::ui::renderer::FluentModalKind;
        let (card, primary_rc, secondary_rc, extra_rc, presets) =
            Renderer::fluent_modal_rects(self.layout.client, self.modal_kind);
        if !theme::contains(card, x, y) {
            self.close_fluent_modal();
            return;
        }
        match self.modal_kind {
            FluentModalKind::ShareCodeShow => {
                if theme::contains(primary_rc, x, y) {
                    copy_text_to_clipboard(self.hwnd, &self.modal_share_code);
                    self.modal_share_copied = true;
                    self.invalidate();
                } else if theme::contains(secondary_rc, x, y) {
                    self.close_fluent_modal();
                } else if theme::contains(extra_rc, x, y) {
                    if let Some(h) = self.wan_share_sender.take() {
                        h.stop();
                    }
                    self.lan_ws.transfer_status_text =
                        crate::ui::i18n::t("share.status.stopped").to_string();
                    self.close_fluent_modal();
                } else if theme::contains(presets[0], x, y) {
                    // Regenerate: stop the current session (mapping + tunnel are torn down) and
                    // start a fresh session with a new session_id/code.
                    if let Some(h) = self.wan_share_sender.take() {
                        h.stop();
                    }
                    // Give the old listener thread a moment to drop the fixed port before the
                    // new session tries to bind it.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    self.close_fluent_modal();
                    self.start_wan_share_code_modal();
                } else if theme::contains(presets[1], x, y) {
                    if let Some(h) = &self.wan_share_sender {
                        h.disconnect_peer();
                    }
                    self.modal_share_status =
                        crate::ui::i18n::t("share.disconnect_peer").to_string();
                    self.invalidate();
                } else if theme::contains(presets[2], x, y) {
                    self.modal_share_skip_cache = !self.modal_share_skip_cache;
                    if let Some(h) = &self.wan_share_sender {
                        h.set_skip_build_caches(self.modal_share_skip_cache);
                    }
                    self.invalidate();
                } else if theme::contains(presets[3], x, y) {
                    let next = !self.modal_share_clipboard_sync;
                    self.toggle_clipboard_portal_sync(next);
                    self.invalidate();
                }
            }
            FluentModalKind::ShareCodeEnter => {
                if theme::contains(extra_rc, x, y) {
                    if let Some(clip) = read_text_from_clipboard(self.hwnd) {
                        self.modal_input_text = clip.trim().to_string();
                        self.invalidate();
                    }
                } else if theme::contains(primary_rc, x, y) {
                    let code = self.modal_input_text.clone();
                    self.start_persistent_receive_share_code(code);
                } else if theme::contains(secondary_rc, x, y) {
                    self.close_fluent_modal();
                }
            }
            FluentModalKind::SpeedLimit => {
                let preset_vals: [u32; 6] = [0, 10, 25, 50, 100, 250];
                for (i, &val) in preset_vals.iter().enumerate() {
                    if theme::contains(presets[i], x, y) {
                        self.modal_speed_mb = val;
                        self.modal_input_text = if val == 0 { String::new() } else { val.to_string() };
                        self.invalidate();
                        return;
                    }
                }
                if theme::contains(primary_rc, x, y) {
                    self.apply_speed_limit_mb(self.modal_speed_mb);
                    self.close_fluent_modal();
                } else if theme::contains(secondary_rc, x, y) {
                    self.close_fluent_modal();
                }
            }
            FluentModalKind::LanIncomingOffer => {
                let decision = if theme::contains(primary_rc, x, y) {
                    Some(crate::net_transfer::engine::OfferDecision::Accept)
                } else if theme::contains(extra_rc, x, y) {
                    Some(crate::net_transfer::engine::OfferDecision::AcceptAndTrust)
                } else if theme::contains(secondary_rc, x, y) {
                    Some(crate::net_transfer::engine::OfferDecision::Decline)
                } else {
                    None
                };
                if let Some(decision) = decision {
                    if let Some(offer) = self.lan_ws.incoming_offer.take() {
                        if let Some(service) = &self.lan_ws.service {
                            service.respond_to_offer(offer.session_token, decision);
                        }
                    }
                    self.close_fluent_modal();
                }
            }
            FluentModalKind::About => {
                if theme::contains(primary_rc, x, y) {
                    let text = self
                        .modal_about_specs
                        .iter()
                        .map(|(k, v)| format!("{k}: {v}"))
                        .collect::<Vec<_>>()
                        .join("\r\n");
                    copy_text_to_clipboard(self.hwnd, &text);
                    self.modal_about_copied = true;
                    self.invalidate();
                } else if theme::contains(secondary_rc, x, y) {
                    self.close_fluent_modal();
                }
            }
            FluentModalKind::ConfirmTransfer => {
                if theme::contains(primary_rc, x, y) {
                    let kind = self.pending_confirm_kind.take().unwrap_or(self.current_kind);
                    self.close_fluent_modal();
                    self.confirmed_in_app = true;
                    self.start_operation(kind);
                    self.confirmed_in_app = false;
                } else if theme::contains(secondary_rc, x, y) {
                    self.pending_confirm_kind = None;
                    self.close_fluent_modal();
                }
            }
            FluentModalKind::None => {}
        }
    }

    fn _legacy_about_unused(&mut self) {
        let mut about_msg = if self.is_pro() {
            format!(
                "SuperCopy {} [Pro Edition - Activated]\n\nFast, native file copy and move for Windows.\nLicensed to this PC (Hardware Locked).",
                crate::platform::updater::Updater::get_current_version()
            )
        } else {
            format!(
                "SuperCopy {}\n\nFast, native file copy and move for Windows.\nFree Standard Edition.",
                crate::platform::updater::Updater::get_current_version()
            )
        };
        // Online licence details (tier, expiry and the offline-grace window) belong in About as
        // well as the licence dialog: the user must be able to see when a reconnect is due.
        if let Some(licence) = crate::platform::activation::current_license() {
            let now = crate::platform::activation::unix_now();
            let summary = crate::platform::activation::summarize_license(&licence, now);
            let expiry_text =
                crate::ui::license_dialog::localized_expiry_text(&licence, now);
            let grace_text = crate::ui::license_dialog::localized_grace_text(&licence, now);
            let licence_block = crate::ui::i18n::fill_template(
                crate::ui::i18n::t("license.about.online"),
                &[
                    &licence.license_uuid,
                    &summary.tier,
                    &expiry_text,
                    &grace_text,
                ],
            );
            about_msg.push_str("\n\n");
            about_msg.push_str(&licence_block);
            if summary.expired {
                about_msg.push('\n');
                about_msg.push_str(crate::ui::i18n::t("license.online.warning.expired"));
            } else if summary.offline_grace_expired {
                about_msg.push('\n');
                about_msg.push_str(crate::ui::i18n::t("license.online.warning.grace_ended"));
            }
        }
        dialogs::show_info(self.hwnd, &about_msg);
    }

    pub fn is_pro(&self) -> bool {
        #[cfg(feature = "no-activation")]
        {
            return true;
        }
        #[cfg(not(feature = "no-activation"))]
        {
            crate::platform::license::is_pro_activated(&self.settings.license_key)
        }
    }

    pub fn update_title(&self) {
        if !self.hwnd.is_invalid() {
            let base = if cfg!(feature = "no-activation") {
                "SuperCopy"
            } else if self.is_pro() {
                "SuperCopy Pro [Activated]"
            } else {
                "SuperCopy"
            };
            let title_str = if crate::platform::security::is_process_elevated() {
                format!("{base} {}", crate::ui::i18n::t("app.title.admin_suffix"))
            } else {
                base.to_owned()
            };
            let wide = to_wide(&title_str);
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR::from_raw(wide.as_ptr()));
            }
        }
    }

    fn open_phone_remote_dialog(&mut self) {
        if self.web_remote.is_none() {
            let recv_dir = if !self.settings.lan_receive_dir.trim().is_empty() {
                std::path::PathBuf::from(self.settings.lan_receive_dir.trim())
            } else if !self.destination.trim().is_empty() {
                std::path::PathBuf::from(self.destination.trim())
            } else {
                std::env::var_os("USERPROFILE")
                    .map(|p| std::path::PathBuf::from(p).join("Downloads").join("SuperCopy"))
                    .unwrap_or_else(|| std::path::PathBuf::from("C:\\SuperCopy"))
            };
            let _ = std::fs::create_dir_all(&recv_dir);
            let hwnd_raw = self.hwnd.0 as isize;
            let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || unsafe {
                let h = HWND(hwnd_raw as *mut core::ffi::c_void);
                let _ = PostMessageW(h, WM_TIMER, WPARAM(MOTION_TIMER_ID), LPARAM(0));
            });
            match crate::net_transfer::web_remote::WebRemoteServer::start(recv_dir, Some(cb)) {
                Ok(srv) => {
                    self.web_remote = Some(srv);
                }
                Err(err) => {
                    let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(
                        crate::ui::i18n::t("lan.remote.title"),
                        err.to_string(),
                    )
                    .button(crate::ui::i18n::t("job.close"), true);
                    let _ = crate::ui::fluent_dialog::show_fluent_dialog(
                        self.hwnd,
                        &spec,
                        self.is_dark(),
                        self.dpi,
                    );
                    return;
                }
            }
        }
        if let Some(srv) = &self.web_remote {
            let url = srv.url_with_pin();
            let pin = srv.pin.clone();
            let stop = crate::ui::whats_new_dialog::show_phone_remote_dialog(
                self.hwnd,
                &url,
                &pin,
                self.is_dark(),
                self.dpi,
            );
            if stop {
                if let Some(mut s) = self.web_remote.take() {
                    s.shutdown();
                }
            }
        }
    }

    fn open_license_dialog(&mut self) {
        #[cfg(feature = "no-activation")]
        {
            return;
        }
        #[cfg(not(feature = "no-activation"))]
        {
            self.hide_tooltip();
            if self.self_test_mode || self.hwnd.is_invalid() {
                return;
            }
            let res = crate::ui::license_dialog::show_license_dialog(
                self.hwnd,
                &self.settings.license_key,
                self.is_dark(),
                self.dpi,
            );
            if res.activated {
                self.settings.license_key = res.key;
                let _ = self.settings.save();
                self.update_title();
                self.invalidate();
            }
        }
    }

    fn set_explorer_menu(&mut self, install: bool) {
        self.hide_tooltip();
        if self.self_test_mode {
            return;
        }
        let result: Result<(), String> = if install {
            // Use the current Settings (Integration page) instead of the settings-less verb set so
            // the Tools menu registers exactly what the dialog shows.
            ShellIntegration::install_with_settings(&self.settings).map(|_notes| ())
        } else {
            ShellIntegration::uninstall()
        };
        match result {
            Err(error) => {
                let message = if error.is_empty() {
                    if install {
                        "The Explorer menu could not be installed.".to_owned()
                    } else {
                        "The Explorer menu could not be removed.".to_owned()
                    }
                } else {
                    error
                };
                self.show_info(&message);
            }
            Ok(()) => {
                self.result_text = if install {
                    "Explorer menu installed".to_owned()
                } else {
                    "Explorer menu removed".to_owned()
                };
                self.update_tray_text();
                self.invalidate();
            }
        }
    }

    // ---- Snapshots ---------------------------------------------------------------------------

    fn on_snapshot_progress(&mut self) {
        self.snapshot
            .progress_posted
            .store(false, Ordering::Release);
        if self.scanning {
            // Only stale messages from the previous run can arrive while the list is built.
            return;
        }
        // `infoUpdateSpanMs` (250/500/1000 ms) is the status-strip refresh cadence: coalesce the
        // applied progress updates and let the retry timer (same span) repost the pending snapshot.
        if self.running {
            // SAFETY: GetTickCount64 has no preconditions.
            let now = unsafe { GetTickCount64() };
            let span = u64::from(self.settings.info_update_span_ms.clamp(100, 250));
            if self.last_info_update_tick != 0
                && now.saturating_sub(self.last_info_update_tick) < span
            {
                self.snapshot.retry_needed.store(true, Ordering::Release);
                return;
            }
            self.last_info_update_tick = now;
        }
        let generation = self.snapshot.run_generation.load(Ordering::Acquire);
        {
            let mut state = self.snapshot.lock();
            if state.has_pending_progress {
                if state.pending_progress_generation == generation {
                    self.progress = state.pending_progress.clone();
                    self.has_progress = true;
                }
                state.has_pending_progress = false;
            }
        }
        if let Some(engine) = self.engine.as_ref() {
            self.paused = engine.is_paused();
        }
        // One sample per applied status update: total from the engine, source/destination from the
        // process I/O counters (real per-direction throughput).
        // SAFETY: GetTickCount64 has no preconditions.
        let sampled_at = unsafe { GetTickCount64() };
        self.speed_sampler.sample(
            sampled_at,
            self.progress.completed_bytes,
            crate::platform::speed::process_io_counters(),
            self.progress.current_speed_bps,
        );
        // Keep the Fluent sparkline fed with the engine's real throughput.
        self.speed_samples
            .push(self.progress.current_speed_bps.max(0.0) as f32);
        if self.speed_samples.len() > SPEED_HISTORY_SAMPLES {
            self.speed_samples.remove(0);
        }
        if self.running {
            // One coalesced 16 ms transition timer while progress is moving (contract 2.7).
            let duration = theme::motion_duration(self.reduced_motion, theme::MOTION_NORMAL_MS);
            self.start_motion(duration);
        } else {
            self.snap_progress();
        }
        self.update_tray_text();
        self.invalidate();
        self.refresh_tooltip();
    }

    fn on_snapshot_item(&mut self) {
        self.snapshot.items_posted.store(false, Ordering::Release);
        let generation = self.snapshot.run_generation.load(Ordering::Acquire);
        let items = {
            let mut state = self.snapshot.lock();
            std::mem::take(&mut state.pending_items)
        };
        let mut changed = false;
        for pending in items {
            if pending.generation != generation {
                continue; // stale update from a previous run (UI-3)
            }
            if pending.verified {
                self.item_verified.insert(pending.id, true);
                changed = true;
            }
            let previous = self
                .item_states
                .get(&pending.id)
                .copied()
                .unwrap_or(ItemState::Pending);
            if previous == pending.state {
                continue;
            }
            self.item_states.insert(pending.id, pending.state);
            if pending.state == ItemState::Failed {
                let failed_path = self
                    .item_id_to_source
                    .get(&pending.id)
                    .cloned()
                    .or_else(|| {
                        self.item_id_to_entry
                            .get(&pending.id)
                            .and_then(|&idx| self.entries.get(idx))
                            .map(|e| e.path.clone())
                    });
                if let Some(path) = failed_path {
                    if !self.last_failed_sources.contains(&path) {
                        self.last_failed_sources.push(path);
                    }
                }
            }
            self.apply_item_state_to_entry(pending.id, previous, pending.state);
            changed = true;
        }
        if changed {
            self.invalidate();
            self.refresh_tooltip();
        }
    }

    fn on_snapshot_state(&mut self) {
        self.snapshot.state_posted.store(false, Ordering::Release);
        let generation = self.snapshot.run_generation.load(Ordering::Acquire);
        let state = {
            let mut snapshot = self.snapshot.lock();
            if snapshot.has_pending_state && snapshot.pending_state_generation == generation {
                let state = snapshot.pending_state;
                snapshot.has_pending_state = false;
                Some(state)
            } else {
                snapshot.has_pending_state = false;
                None
            }
        };
        let Some(state) = state else {
            return;
        };
        self.engine_state = state;
        if is_terminal_state(state) {
            self.last_elapsed_seconds = self.run_elapsed_seconds();
            self.running = false;
            self.paused = false;
            self.cancel_pending = false;
            // The run is over for the cross-process limiter too: another instance may start.
            self.release_run_slot();
            self.speed_sampler.reset();
            self.speed_samples.clear();
            self.last_info_update_tick = 0;
            // Non-blocking drain (`HZ-4`): if any SMB worker thread is still closing handles,
            // retire the old engine on a background reaper thread and allocate a fresh one so the
            // UI message loop NEVER stalls with `(Not Responding)`.
            if let Some(mut engine) = self.engine.take() {
                if engine.wait_for(Duration::from_millis(0)) {
                    self.engine = Some(engine);
                } else {
                    engine.set_progress_callback(None);
                    engine.set_item_status_callback(None);
                    engine.set_conflict_callback(None);
                    engine.set_state_change_callback(None);
                    std::thread::Builder::new()
                        .name("supercopy-engine-reaper".to_owned())
                        .spawn(move || {
                            engine.wait();
                        })
                        .ok();
                    self.engine = None;
                    self.ensure_engine();
                }
            }
            self.on_snapshot_item();
            self.recompute_entry_states();
            let details = crate::core::engine::failure_details();
            if let Some(first) = details.first() {
                let flat: String = first
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" — ");
                self.last_failure_reason = crate::core::remote::mask_url_password(&flat);
            } else if state == EngineState::Failed {
                self.last_failure_reason = crate::ui::i18n::tf("fluent.active.status_failed").to_owned();
            }
            if (state == EngineState::Failed || self.progress.failed_files > 0)
                && self.last_failed_sources.is_empty()
            {
                self.last_failed_sources = self.entries.iter().map(|e| e.path.clone()).collect();
            }
            if self.transfer_mode.is_delete() && state == EngineState::Completed {
                // Use in-memory item states instead of synchronous `file_exists` / `directory_exists`
                // on the UI thread (avoids UNC freezes on DeleteAll completion, `HZ-4`).
                let states = self.entry_states.clone();
                let mut idx = 0usize;
                self.entries.retain(|_| {
                    let keep = states
                        .get(idx)
                        .copied()
                        .map(|s| s != ItemState::Done)
                        .unwrap_or(false);
                    idx += 1;
                    keep
                });
                self.build_entry_index();
            }
            self.snap_progress();
            self.update_edit_chrome();
            self.update_menu_state();
            self.result_text = engine_state_text(state);
            // The History page reads only real, finished runs.
            self.record_history(state);
            if self.unattended {
                // Scheduled run: write the job log, post the exit code and skip every notification,
                // completion action and dialog (0 = clean completion, 1 = failures/cancel/fail).
                let code = if state == EngineState::Completed && self.progress.failed_files == 0 {
                    0
                } else {
                    1
                };
                self.finish_unattended(
                    code,
                    &format!(
                        "state={:?} mode={}",
                        state,
                        self.transfer_mode.label()
                    ),
                );
                return;
            }
            if matches!(
                state,
                EngineState::Completed | EngineState::Failed | EngineState::Cancelled
            ) && !self.self_test_mode
            {
                let mut text = String::new();
                let mut warning = false;
                match state {
                    EngineState::Completed => {
                        if self.transfer_mode.is_delete() {
                            if self.progress.failed_files > 0 {
                                let fail_s = self.progress.failed_files.to_string();
                                text = crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("notif.delete_partial"),
                                    &[&fail_s],
                                );
                                warning = true;
                            } else {
                                text = crate::ui::i18n::tf("notif.delete_done").to_owned();
                            }
                        } else if self.progress.failed_files > 0 {
                            let fail_s = self.progress.failed_files.to_string();
                            text = crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("notif.transfer_partial"),
                                &[&fail_s],
                            );
                            warning = true;
                        } else {
                            let done_s = self.progress.completed_files.max(1).to_string();
                            text = crate::ui::i18n::fill_template(
                                crate::ui::i18n::tf("notif.transfer_done"),
                                &[&done_s],
                            );
                        }
                    }
                    EngineState::Cancelled => {
                        text = crate::ui::i18n::tf("notif.transfer_cancelled").to_owned();
                        warning = true;
                    }
                    EngineState::Failed => {
                        text = crate::ui::i18n::tf("notif.transfer_failed").to_owned();
                        warning = true;
                    }
                    _ => {}
                }
                if !text.is_empty() {
                    let title = if warning {
                        crate::ui::i18n::tf("notif.title.notice")
                    } else {
                        crate::ui::i18n::tf("notif.title.complete")
                    };
                    self.notify_transfer_complete(title, &text, warning);
                }
            }
            // Notifications are visual only (DESIGN.md PH2-2): the removed sound controls cannot
            // bring audible feedback back, so nothing plays here.
            if state == EngineState::Completed && !self.self_test_mode {
                match self.settings.on_completion {
                    crate::core::CompletionAction::None
                    | crate::core::CompletionAction::Notify
                    | crate::core::CompletionAction::RunCommand => {}
                    crate::core::CompletionAction::Sleep => {
                        let _ = std::process::Command::new("rundll32.exe")
                            .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                            .spawn();
                    }
                    crate::core::CompletionAction::Shutdown => {
                        let _ = std::process::Command::new("shutdown.exe")
                            .args(["/s", "/t", "60", "/c", "SuperCopy transfer completed."])
                            .spawn();
                    }
                }
                let post_cmd = self.settings.post_command.trim().to_string();
                if !post_cmd.is_empty() {
                    let _ = std::process::Command::new("cmd.exe")
                        .args(["/c", &post_cmd])
                        .spawn();
                }
                let webhook = self.settings.webhook_url.trim().to_string();
                if !webhook.is_empty() {
                    let success = self.progress.failed_files == 0;
                    let files = self.progress.completed_files;
                    let total_files = self.progress.total_files;
                    let failed = self.progress.failed_files;
                    let bytes = self.progress.completed_bytes;
                    std::thread::spawn(move || {
                        let payload = format!(
                            r#"{{"event":"completed","success":{},"files":{},"total_files":{},"failed":{},"bytes":{}}}"#,
                            success, files, total_files, failed, bytes
                        );
                        if let Err(err) =
                            crate::platform::webhook::post_json(&webhook, &payload, 10_000)
                        {
                            crate::platform::console::log_event(
                                "WEBHOOK",
                                &format!("Completion WebHook failed: {err}"),
                            );
                        }
                    });
                }
            }
            if self.settings.defender_bypass && crate::platform::security::is_process_elevated() {
                let _ = crate::platform::defender::remove_process_exclusion("SuperCopy.exe");
            }
            if !self.self_test_mode && self.settings.file_log_enabled {
                let log_file = self.settings.effective_log_path();
                if !log_file.is_empty() {
                    if let Some(parent) = std::path::Path::new(&log_file).parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_file) {
                        use std::io::Write;
                        let _ = writeln!(
                            f,
                            "[SuperCopy] mode={} state={:?} files={}/{} failed={} bytes={}/{} dest=\"{}\"",
                            self.transfer_mode.label(),
                            state,
                            self.progress.completed_files,
                            self.progress.total_files,
                            self.progress.failed_files,
                            self.progress.completed_bytes,
                            self.progress.total_bytes,
                            self.destination
                        );
                    }
                }
            }
            if state != EngineState::Cancelled {
                if let Some(next_batch) = self.pending_batches.pop_front() {
                    self.start_pending_batch(next_batch);
                    return;
                }
            }
            if self.maybe_auto_close_after_run(state) {
                // The window was destroyed synchronously; touching it (tray, paint) is invalid.
                return;
            }
        } else if let Some(engine) = self.engine.as_ref() {
            self.paused = engine.is_paused();
        }
        self.update_tray_text();
        self.invalidate();
        self.refresh_tooltip();
    }

    fn ensure_snapshot_posts(&mut self) {
        // UI-thread only. This is the single owner of the coalesced retry timer (N2).
        if self.hwnd.is_invalid() || self.snapshot.torn_down.load(Ordering::Acquire) {
            return;
        }
        let retry_needed = self.snapshot.retry_needed.swap(false, Ordering::AcqRel);
        let (progress_pending, state_pending, items_pending) = {
            let state = self.snapshot.lock();
            (
                state.has_pending_progress,
                state.has_pending_state,
                !state.pending_items.is_empty(),
            )
        };

        let mut post_failed = false;
        if progress_pending && !self.snapshot.progress_posted.swap(true, Ordering::AcqRel) {
            // SAFETY: the window is live; the message is app-private.
            let posted = unsafe { PostMessageW(self.hwnd, MSG_PROGRESS, WPARAM(0), LPARAM(0)) };
            if posted.is_err() {
                self.snapshot
                    .progress_posted
                    .store(false, Ordering::Release);
                post_failed = true;
            }
        }
        if state_pending && !self.snapshot.state_posted.swap(true, Ordering::AcqRel) {
            // SAFETY: the window is live; the message is app-private.
            let posted = unsafe { PostMessageW(self.hwnd, MSG_STATE, WPARAM(0), LPARAM(0)) };
            if posted.is_err() {
                self.snapshot.state_posted.store(false, Ordering::Release);
                post_failed = true;
            }
        }
        if items_pending && !self.snapshot.items_posted.swap(true, Ordering::AcqRel) {
            // SAFETY: the window is live; the message is app-private.
            let posted = unsafe { PostMessageW(self.hwnd, MSG_ITEM, WPARAM(0), LPARAM(0)) };
            if posted.is_err() {
                self.snapshot.items_posted.store(false, Ordering::Release);
                post_failed = true;
            }
        }

        // SAFETY: the window is live; the timer belongs to this window.
        unsafe {
            if progress_pending || state_pending || items_pending || retry_needed || post_failed {
                let _ = SetTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID, 200, None);
            } else {
                let _ = KillTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID);
            }
        }
    }

    fn on_snapshot_retry_timer(&mut self) {
        if self.poll_pending_scan_completion() {
            return;
        }
        self.snapshot.retry_needed.store(false, Ordering::Release);
        self.ensure_snapshot_posts();
        if self.hwnd.is_invalid() {
            return;
        }
        let pending = {
            let state = self.snapshot.lock();
            state.has_pending_progress || state.has_pending_state || !state.pending_items.is_empty()
        };
        if !pending && !self.scanning {
            // SAFETY: the window is live; the timer belongs to this window.
            unsafe {
                let _ = KillTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID);
            }
        }
    }

    // ---- Layout / interaction ----------------------------------------------------------------

    fn compute_layout_internal(&mut self) {
        if self.hwnd.is_invalid() {
            self.layout = Layout::default();
            return;
        }
        let mut client = RECT::default();
        // SAFETY: the window is live; RECT is an out-parameter.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let scale = if self.dpi == 0 {
            1.0
        } else {
            self.dpi as f32 / 96.0
        };
        let width = ((client.right - client.left) as f32 / scale).max(1.0);
        let height = ((client.bottom - client.top) as f32 / scale).max(1.0);
        let sidebar_visible = !self.sidebar_collapsed && self.fluent_sidebar_tab != TAB_SETTINGS;
        self.layout = Layout::compute_with_graph_expanded(
            width,
            height,
            self.dpi,
            sidebar_visible,
            self.console_open,
            self.browser_dual_pane,
            [
                self.browser_panes[0].filter_open,
                self.browser_panes[1].filter_open,
            ],
            self.browser_split_ratio,
            if self.fluent_sidebar_tab == TAB_SETTINGS {
                0.0
            } else {
                self.sidebar_anim_t
            },
            self.console_anim_t,
            self.active_graph_expanded,
        );
        self.layout
            .apply_browser_column_order(self.settings.browser_column_order);
        self.layout
            .apply_sidebar_sub_items(self.composer_open, self.lan_ws.p2p_live);
        if self.fluent_sidebar_tab == TAB_SETTINGS {
            self.d2d_settings
                .build_snapshot(self.layout.client, &self.settings);
        }
        self.layout.rail_scroll_offset = self.rail_scroll_offset;
        // The composer page lays the legacy form/list/rail out for the sheet's interior, so source
        // item selection (`Remove` / `Clear`) and right-hand transfer options stay cohesive.
        if self.composer_open && !theme::is_empty(self.layout.composer_sheet) {
            let sheet = self.layout.composer_sheet;
            let inner_width = theme::width(sheet).max(1.0);
            let inner_height =
                (theme::height(sheet) - theme::K_FLUENT_COMPOSER_HEADER_HEIGHT).max(1.0);
            self.composer_layout = Layout::compute(inner_width, inner_height, self.dpi);
            self.composer_layout.rail_scroll_offset = self.rail_scroll_offset;
        }

        let form = if self.composer_open {
            self.composer_layout.clone()
        } else {
            self.layout.clone()
        };
        let row_count = self.entries.len() as i32;
        self.scroll_offset = self
            .scroll_offset
            .clamp(0, (row_count - form.visible_rows).max(0));
        if self.focused_row >= row_count {
            self.focused_row = if row_count > 0 { row_count - 1 } else { -1 };
        }
        let rail_content_bottom = form
            .rail_transfer
            .bottom
            .max(form.rail_options.bottom)
            .max(form.rail_performance.bottom);
        let rail_content_height = rail_content_bottom - form.options_rail.top;
        let rail_viewport = theme::height(form.options_rail);
        self.rail_scroll_offset = self
            .rail_scroll_offset
            .clamp(0.0, (rail_content_height - rail_viewport).max(0.0));
        self.layout.rail_scroll_offset = self.rail_scroll_offset;

        if !self.settings_view.is_invalid() && self.fluent_sidebar_tab == 2 {
            self.position_settings_view(false);
        }

        // Keep the keyboard focus on a control that exists in this state.
        let mut order = [UiHit::None; FOCUS_ORDER_CAPACITY];
        let count = self.build_focus_order(&mut order);
        if count > 0 && focus_index(&order[..count], self.focused) < 0 {
            self.focused = order[0];
        }
    }

    /// Snapshot of the custom-rendered UI for the in-process MSAA provider
    /// (`WM_GETOBJECT` → `LresultFromObject`; see `crate::ui::accessibility`).
    ///
    /// Only controls that are actually drawn are exposed: the Fluent shell, the queue rows the
    /// layout shows, and — on the composer page — the legacy form controls mapped into the sheet.
    fn accessible_snapshot(&self) -> crate::ui::accessibility::AccessibleSnapshot {
        use crate::ui::accessibility::{
            AccessibleItem, AccessibleSnapshot, ROLE_SYSTEM_CHECKBUTTON, ROLE_SYSTEM_LISTITEM,
            ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_STATICTEXT, STATE_SYSTEM_CHECKED,
            STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_FOCUSED, STATE_SYSTEM_NORMAL,
            STATE_SYSTEM_SELECTED, STATE_SYSTEM_UNAVAILABLE,
        };
        use crate::ui::i18n::{t, tf};
        use crate::ui::layout::UiHit;

        let mut items: Vec<AccessibleItem> = Vec::new();
        let hwnd = self.hwnd;
        let dpi = self.dpi;
        let mut push = |rect: D2D_RECT_F, name: &str, value: &str, role: u32, state: u32| {
            if crate::ui::layout::rect_is_empty(&rect) {
                return;
            }
            let (left, top, width, height) = crate::ui::accessibility::screen_rect(hwnd, rect, dpi);
            items.push(AccessibleItem {
                name: name.to_owned(),
                description: String::new(),
                value: value.to_owned(),
                default_action: String::new(),
                role,
                state,
                left,
                top,
                width,
                height,
            });
        };
        let focused = |hit: UiHit| -> u32 {
            if self.focused == hit {
                STATE_SYSTEM_FOCUSED
            } else {
                0
            }
        };
        let button = |hit: UiHit, enabled: bool| -> u32 {
            let mut state = STATE_SYSTEM_FOCUSABLE | focused(hit);
            if !enabled {
                state |= STATE_SYSTEM_UNAVAILABLE;
            }
            state
        };

        if self.startup_preparing {
            // The startup layer has no controls; announcing the shell would be a lie.
            return AccessibleSnapshot {
                name: t("ui.app_name").to_owned(),
                description: String::new(),
                items,
            };
        }

        // ---- Fluent shell ------------------------------------------------------------------
        push(
            self.layout.sidebar_hamburger,
            if self.sidebar_collapsed {
                tf("fluent.nav.toggle.show")
            } else {
                tf("fluent.nav.toggle.hide")
            },
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::SidebarHamburger, true),
        );
        push(
            self.layout.app_menu_button,
            tf("fluent.caption.more"),
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::AppMenuOverflow, true),
        );
        if self.console_open && !theme::is_empty(self.layout.console_drawer) {
            push(
                self.layout.console_btn_native,
                tf("console.drawer.native"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::ConsoleDrawerNative, true),
            );
            push(
                self.layout.console_btn_copy,
                tf("console.drawer.copy"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::ConsoleDrawerCopy, true),
            );
            push(
                self.layout.console_btn_clear,
                tf("console.drawer.clear"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::ConsoleDrawerClear, true),
            );
            push(
                self.layout.console_btn_close,
                tf("fluent.composer.close"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::ConsoleDrawerClose, true),
            );
        }
        push(
            self.layout.search_box,
            tf("fluent.search"),
            &self.search_query,
            ROLE_SYSTEM_STATICTEXT,
            STATE_SYSTEM_FOCUSABLE | focused(UiHit::SearchBox),
        );
        push(
            self.layout.caption_minimize,
            tf("fluent.caption.minimize"),
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::CaptionMinimize, true),
        );
        push(
            self.layout.caption_maximize,
            if self.is_maximized() {
                tf("fluent.caption.restore")
            } else {
                tf("fluent.caption.maximize")
            },
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::CaptionMaximize, true),
        );
        push(
            self.layout.caption_close,
            tf("fluent.caption.close"),
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::CaptionClose, true),
        );
        for (rect, hit, label, active) in [
            (
                self.layout.sidebar_nav_transfers,
                UiHit::SidebarNavTransfers,
                tf("fluent.nav.transfers"),
                self.fluent_sidebar_tab == 0,
            ),
            (
                self.layout.sidebar_nav_history,
                UiHit::SidebarNavHistory,
                tf("fluent.nav.history"),
                self.fluent_sidebar_tab == 1,
            ),
            (
                self.layout.sidebar_nav_sites,
                UiHit::SidebarNavSites,
                tf("fluent.nav.sites"),
                self.fluent_sidebar_tab == TAB_REMOTE_SITES,
            ),
            (
                self.layout.sidebar_nav_lan,
                UiHit::SidebarNavLan,
                tf("fluent.nav.lan"),
                self.fluent_sidebar_tab == TAB_LAN_TRANSFER,
            ),
        ] {
            push(
                rect,
                label,
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(hit, true) | if active { STATE_SYSTEM_SELECTED } else { 0 },
            );
        }
        for (index, device) in self.fluent_devices().iter().enumerate() {
            let rect = if index == 0 {
                self.layout.sidebar_device_pc
            } else {
                self.layout.sidebar_device_t7
            };
            let hit = if index == 0 {
                UiHit::SidebarDevicePc
            } else {
                UiHit::SidebarDeviceT7
            };
            push(
                rect,
                &device.title,
                &device.subtitle,
                ROLE_SYSTEM_PUSHBUTTON,
                button(hit, true) | if device.selected { STATE_SYSTEM_SELECTED } else { 0 },
            );
        }
        if self.layout.sidebar_visible {
            push(
                self.layout.sidebar_add_mount,
                tf("mount.add"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::SidebarAddMount, true),
            );
            push(
                self.layout.sidebar_manage_sites,
                tf("mount.manage"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::SidebarManageSites, true),
            );
            let mounts = self.fluent_mounts();
            for (slot, rect) in self.layout.sidebar_mount_rows.iter().enumerate() {
                let idx = self.mount_scroll + slot;
                let Some(mount) = mounts.get(idx) else {
                    break;
                };
                push(
                    *rect,
                    &mount.title,
                    &mount.subtitle,
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::SidebarMount(idx), mount.disabled_reason.is_none())
                        | if mount.selected { STATE_SYSTEM_SELECTED } else { 0 },
                );
            }
        }
        push(
            self.layout.sidebar_settings,
            tf("fluent.nav.settings"),
            "",
            ROLE_SYSTEM_PUSHBUTTON,
            button(UiHit::SidebarSettings, true) | if self.fluent_sidebar_tab == 2 { STATE_SYSTEM_SELECTED } else { 0 },
        );

        if self.composer_open {
            push(
                self.layout.composer_close,
                tf("fluent.caption.close"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::ComposerClose, true),
            );
            // Legacy form controls, mapped into the sheet.
            let sheet = self.layout.composer_sheet;
            let dx = sheet.left;
            let dy = sheet.top + theme::K_FLUENT_COMPOSER_HEADER_HEIGHT;
            let form = &self.composer_layout;
            let shift = |rect: D2D_RECT_F| {
                theme::rect(rect.left + dx, rect.top + dy, rect.right + dx, rect.bottom + dy)
            };
            let draft_mode = self.running && self.composer_open;
            let draft_can_remove = if draft_mode {
                self.composer_draft_entries.iter().any(|e| e.selected)
            } else {
                !self.running && self.any_selected()
            };
            let draft_can_clear = if draft_mode {
                !self.composer_draft_entries.is_empty()
            } else {
                !self.running && !self.entries.is_empty()
            };
            let draft_can_start = if draft_mode {
                !self.composer_draft_entries.is_empty()
                    && (self.transfer_mode.is_delete()
                        || self.transfer_mode.is_verify()
                        || !trim_copy(&self.composer_draft_destination).is_empty())
            } else {
                !self.running && !self.entries.is_empty()
            };
            for (rect, hit, label, enabled) in [
                (form.add_files, UiHit::AddFiles, t("ui.add_files"), true),
                (form.add_folder, UiHit::AddFolder, t("ui.add_folder"), true),
                (form.remove_button, UiHit::Remove, t("ui.remove"), draft_can_remove),
                (form.clear_button, UiHit::Clear, t("ui.clear"), draft_can_clear),
                (form.browse_button, UiHit::Browse, t("ui.browse"), true),
                (form.swap_button, UiHit::SwapPaths, t("ui.swap"), true),
                (
                    form.action_copy,
                    UiHit::Copy,
                    if self.mode_index == 1
                        && !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        tf("fluent.composer.start_move")
                    } else {
                        tf("fluent.composer.start_copy")
                    },
                    draft_can_start,
                ),
            ] {
                let actual_rect = if hit == UiHit::Copy
                    && !theme::is_empty(form.action_copy)
                    && !theme::is_empty(form.action_move)
                {
                    theme::rect(
                        form.action_copy.left,
                        form.action_copy.top,
                        form.action_move.right,
                        form.action_copy.bottom,
                    )
                } else {
                    rect
                };
                push(shift(actual_rect), label, "", ROLE_SYSTEM_PUSHBUTTON, button(hit, enabled));
            }
            for (rect, hit, label, checked) in [
                (form.rail_verify, UiHit::RailVerify, t("ui.opt_verify"), self.options.verify),
                (
                    form.rail_timestamps,
                    UiHit::RailTimestamps,
                    t("ui.opt_timestamps"),
                    self.options.preserve_timestamps,
                ),
                (
                    form.rail_attributes,
                    UiHit::RailAttributes,
                    t("ui.opt_attributes"),
                    self.options.preserve_attributes,
                ),
                (form.rail_acl, UiHit::RailAcl, t("ui.opt_acl"), self.options.preserve_acl),
            ] {
                push(
                    shift(rect),
                    label,
                    "",
                    ROLE_SYSTEM_CHECKBUTTON,
                    STATE_SYSTEM_FOCUSABLE
                        | focused(hit)
                        | if checked { STATE_SYSTEM_CHECKED } else { 0 },
                );
            }
            for row in 0..form.visible_rows.max(0) {
                let index = self.scroll_offset + row;
                if index < 0 || index as usize >= self.entries.len() {
                    break;
                }
                let entry = &self.entries[index as usize];
                push(
                    shift(crate::ui::layout::list_row_rect(form, index)),
                    &leaf_name(&entry.path),
                    &format_bytes_for_ui(entry.size),
                    ROLE_SYSTEM_LISTITEM,
                    if self.focused_row == index {
                        STATE_SYSTEM_SELECTED | STATE_SYSTEM_FOCUSED
                    } else {
                        STATE_SYSTEM_NORMAL
                    },
                );
            }
        } else if self.fluent_sidebar_tab == TAB_BROWSER {
            let p = self.active_browser_pane();
            let st = &self.browser_panes[p];
            let pl = &self.layout.browser_panes[p];
            let disabled = matches!(
                &st.source,
                Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
            );
            push(
                self.layout.browser_show_hidden,
                tf("browser.show_hidden"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::BrowserToggleHidden, true),
            );
            push(
                self.layout.browser_dual_toggle,
                if self.browser_dual_pane {
                    tf("browser.single_pane")
                } else {
                    tf("browser.dual_pane")
                },
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::BrowserDualToggle, true),
            );
            if self.browser_dual_pane {
                let other_st = &self.browser_panes[1 - p];
                let other_disabled = matches!(
                    &other_st.source,
                    Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                    if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
                );
                let can_transfer = !self.running
                    && !disabled
                    && !other_disabled
                    && !other_st.path.trim().is_empty()
                    && (!st.selected_set.is_empty()
                        || st.selected >= 0
                        || !st.path.is_empty());
                push(
                    self.layout.browser_dual_copy,
                    if p == 0 {
                        tf("browser.dual.copy_right")
                    } else {
                        tf("browser.dual.copy_left")
                    },
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserDualCopy, can_transfer),
                );
                push(
                    self.layout.browser_dual_move,
                    if p == 0 {
                        tf("browser.dual.move_right")
                    } else {
                        tf("browser.dual.move_left")
                    },
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserDualMove, can_transfer),
                );
                push(
                    self.layout.browser_dual_swap,
                    tf("browser.dual.swap"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserDualSwap, true),
                );
                for pane_idx in 0..2 {
                    let pane_l = &self.layout.browser_panes[pane_idx];
                    let pm = self.build_browser_pane_model(pane_idx);
                    push(
                        pane_l.drive_picker,
                        &pm.drive_label,
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(UiHit::BrowserPaneDrivePicker(pane_idx), true),
                    );
                    push(
                        pane_l.btn_up,
                        tf("browser.up"),
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(
                            UiHit::BrowserPaneUp(pane_idx),
                            pm.disabled_reason.is_none() && pm.can_go_up,
                        ),
                    );
                    push(
                        pane_l.btn_refresh,
                        tf("browser.refresh"),
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(
                            UiHit::BrowserPaneRefresh(pane_idx),
                            pm.disabled_reason.is_none() && !pm.loading,
                        ),
                    );
                }
            } else {
                push(
                    self.layout.browser_dest_change,
                    tf("browser.dest.change"),
                    &self.destination,
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserDestChange, true),
                );
                push(
                    self.layout.browser_dest_clear,
                    tf("browser.dest.clear"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserDestClear, !self.destination.trim().is_empty()),
                );
                push(
                    self.layout.browser_up,
                    tf("browser.up"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserUp, !disabled && self.pane_can_go_up(p)),
                );
                push(
                    self.layout.browser_refresh,
                    tf("browser.refresh"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserRefresh, !disabled && !st.loading),
                );
                push(
                    self.layout.browser_add_transfer,
                    tf("browser.add_transfer"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(
                        UiHit::BrowserAddTransfer,
                        !disabled
                            && (!st.selected_set.is_empty()
                                || st.selected >= 0
                                || !st.path.is_empty()),
                    ),
                );
                push(
                    self.layout.browser_set_dest,
                    tf("browser.set_dest"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::BrowserSetDest, !disabled && !st.path.is_empty()),
                );
            }
            if !disabled && !st.loading && st.error.is_empty() {
                for slot in 0..pl.visible_rows {
                    let idx = st.scroll + slot;
                    let Some(entry) = st.entries.get(idx) else {
                        break;
                    };
                    let mut state = STATE_SYSTEM_FOCUSABLE;
                    if self.focused == UiHit::BrowserPaneRow(p, idx)
                        || self.focused == UiHit::BrowserRow(idx)
                    {
                        state |= STATE_SYSTEM_FOCUSED;
                    }
                    if idx as i32 == st.selected || st.selected_set.contains(&idx) {
                        state |= STATE_SYSTEM_SELECTED;
                    }
                    let size_val = if entry.is_dir {
                        String::new()
                    } else {
                        crate::core::browser::format_bytes(entry.size)
                    };
                    push(
                        pl.rows[slot],
                        &entry.name,
                        &format!("{} · {}", size_val, entry.modified),
                        ROLE_SYSTEM_LISTITEM,
                        state,
                    );
                }
            }
        } else {
            // ---- Dashboard ---------------------------------------------------------------
            push(
                self.layout.new_transfer_btn,
                tf("fluent.new_transfer"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::NewTransfer, true),
            );
            if !self.entries.is_empty() {
                if !self.running && !self.last_failed_sources.is_empty() {
                    push(
                        self.layout.active_card_retry_failed,
                        tf("fluent.action.retry_failed"),
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(UiHit::ActiveRetryFailed, true),
                    );
                }
                if !self.running
                    && !self.last_failure_reason.is_empty()
                    && !theme::is_empty(self.layout.active_card_error_toggle)
                {
                    push(
                        self.layout.active_card_error_toggle,
                        tf("fluent.active.hint_expand"),
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(UiHit::ActiveErrorToggle, true),
                    );
                }
                push(
                    self.layout.active_card_pause,
                    if self.paused { t("ui.resume") } else { t("ui.pause") },
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::ActivePause, self.running),
                );
                push(
                    self.layout.active_card_cancel,
                    t("ui.cancel"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::ActiveCancel, self.running),
                );
                push(
                    self.layout.active_card_title,
                    &leaf_name(&self.entries[0].path),
                    &self.result_text,
                    ROLE_SYSTEM_STATICTEXT,
                    STATE_SYSTEM_NORMAL,
                );
            }
            if self.fluent_sidebar_tab == 0 {
                let rows = self
                    .fluent_queue_rows()
                    .len()
                    .min(self.layout.queue_rows_visible.max(0) as usize);
                let row_rects = [
                    self.layout.queue_row_0,
                    self.layout.queue_row_1,
                    self.layout.queue_row_2,
                ];
                let cancel_rects = [
                    self.layout.queue_cancel_0,
                    self.layout.queue_cancel_1,
                    self.layout.queue_cancel_2,
                ];
                let cancel_hits = [
                    UiHit::QueueCancel0,
                    UiHit::QueueCancel1,
                    UiHit::QueueCancel2,
                ];
                for (index, row) in self.fluent_queue_rows().iter().take(rows).enumerate() {
                    push(
                        row_rects[index],
                        &row.name,
                        &format!("{} · {}", row.detail, row.size_text),
                        ROLE_SYSTEM_LISTITEM,
                        STATE_SYSTEM_NORMAL,
                    );
                    push(
                        cancel_rects[index],
                        t("ui.cancel"),
                        "",
                        ROLE_SYSTEM_PUSHBUTTON,
                        button(cancel_hits[index], !self.running),
                    );
                }
            } else if !theme::is_empty(self.layout.fluent_empty_zone) {
                push(
                    self.layout.fluent_empty_add_files,
                    tf("fluent.empty.add_files"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::EmptyAddFiles, !self.running),
                );
                push(
                    self.layout.fluent_empty_add_folder,
                    tf("fluent.empty.add_folder"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::EmptyAddFolder, !self.running),
                );
                push(
                    self.layout.fluent_empty_add_remote,
                    tf("fluent.empty.add_remote"),
                    "",
                    ROLE_SYSTEM_PUSHBUTTON,
                    button(UiHit::EmptyAddRemote, !self.running),
                );
                let rows = ((theme::height(self.layout.fluent_empty_zone) - 16.0)
                    / theme::K_FLUENT_QUEUE_ROW_HEIGHT)
                    .floor()
                    .max(0.0) as usize;
                for (index, entry) in self.history_rows.iter().take(rows).enumerate() {
                    let top = self.layout.fluent_empty_zone.top
                        + 8.0
                        + index as f32 * theme::K_FLUENT_QUEUE_ROW_HEIGHT;
                    push(
                        theme::rect(
                            self.layout.fluent_empty_zone.left,
                            top,
                            self.layout.fluent_empty_zone.right,
                            top + theme::K_FLUENT_QUEUE_ROW_HEIGHT,
                        ),
                        &entry.name,
                        &format!("{} · {} · {}", entry.detail, entry.size_text, entry.status),
                        ROLE_SYSTEM_LISTITEM,
                        STATE_SYSTEM_NORMAL,
                    );
                }
            }
        }
        if self.running && !theme::is_empty(self.layout.footer_mini_pause) {
            push(
                self.layout.footer_mini_pause,
                if self.paused { t("ui.resume") } else { t("ui.pause") },
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::FooterMiniPause, true),
            );
        }
        if !theme::is_empty(self.layout.footer_speed_pill) {
            push(
                self.layout.footer_speed_pill,
                tf("fluent.footer.no_limit"),
                "",
                ROLE_SYSTEM_PUSHBUTTON,
                button(UiHit::FooterSpeedLimit, true),
            );
        }

        AccessibleSnapshot {
            name: t("ui.app_name").to_owned(),
            description: if self.result_text.is_empty() {
                tf("fluent.transfers.subtitle").to_owned()
            } else {
                self.result_text.clone()
            },
            items,
        }
    }

    fn update_edit_position(&mut self) {
        if self.edit.is_invalid() || self.hwnd.is_invalid() {
            return;
        }
        // The destination field only exists on the composer page; outside it the native control
        // must stay hidden or it would float over the dashboard.
        let visible = self.composer_open
            && !self.startup_preparing
            && !theme::is_empty(self.composer_layout.destination_field);
        if !visible {
            // SAFETY: the EDIT is live.
            unsafe {
                let _ = ShowWindow(self.edit, SW_HIDE);
            }
            return;
        }
        // SAFETY: the EDIT is live.
        unsafe {
            let _ = ShowWindow(self.edit, SW_SHOW);
        }
        // Inset horizontally to match `source_field` padding and center the single-line text vertically.
        let sheet = self.layout.composer_sheet;
        let offset_x = sheet.left;
        let offset_y = sheet.top + theme::K_FLUENT_COMPOSER_HEADER_HEIGHT;
        let box_rect = Self::center_edit_rect_dip(
            self.composer_layout.destination_field,
            theme::K_FIELD_PADDING,
            theme::K_FIELD_PADDING,
        );
        let left = theme::px(box_rect.left + offset_x, self.dpi);
        let top = theme::px(box_rect.top + offset_y, self.dpi);
        let width = theme::px(theme::width(box_rect), self.dpi).max(10);
        let height = theme::px(theme::height(box_rect), self.dpi).max(10);
        // SAFETY: the EDIT is live; the position is in client pixels.
        unsafe {
            let _ = SetWindowPos(
                self.edit,
                None,
                left,
                top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn update_edit_font(&mut self) {
        if self.edit.is_invalid() {
            return;
        }
        let family = ui_font_family();
        let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        let height = -(14 * self.dpi as i32 / 96);
        // SAFETY: the face-name string outlives the call; the font is owned by this window.
        let font = unsafe {
            CreateFontW(
                height,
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
                PCWSTR::from_raw(wide.as_ptr()),
            )
        };
        if font.is_invalid() {
            return;
        }
        if !self.edit_font.is_invalid() {
            // SAFETY: the font was created by CreateFontW and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.edit_font.0));
            }
        }
        self.edit_font = font;
        // SAFETY: the EDIT and font are live.
        unsafe {
            let _ = SendMessageW(
                self.edit,
                WM_SETFONT,
                WPARAM(self.edit_font.0 as usize),
                LPARAM(1),
            );
            // The search, path, and filter boxes are native EDITs and follow the same font.
            if !self.search_edit.is_invalid() {
                let _ = SendMessageW(
                    self.search_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
            if !self.path_edit.is_invalid() {
                let _ = SendMessageW(
                    self.path_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
            if !self.filter_edit.is_invalid() {
                let _ = SendMessageW(
                    self.filter_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
            for edit in self.site_ws.all_edits() {
                if !edit.is_invalid() {
                    let _ = SendMessageW(
                        edit,
                        WM_SETFONT,
                        WPARAM(self.edit_font.0 as usize),
                        LPARAM(1),
                    );
                }
            }
            if !self.lan_ws.manual_ip_edit.is_invalid() {
                let _ = SendMessageW(
                    self.lan_ws.manual_ip_edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
        }
    }

    fn update_cue_banner(&self) {
        if !self.edit.is_invalid() {
            let cue = to_wide(crate::ui::i18n::t("ui.dest_hint"));
            // SAFETY: the EDIT and cue string are live; EM_SETCUEBANNER copies the string.
            unsafe {
                let _ = SendMessageW(
                    self.edit,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(cue.as_ptr() as isize),
                );
            }
        }
        if !self.search_edit.is_invalid() {
            let search_cue = to_wide(crate::ui::i18n::tf("fluent.search"));
            unsafe {
                let _ = SendMessageW(
                    self.search_edit,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(search_cue.as_ptr() as isize),
                );
            }
        }
    }

    fn update_edit_chrome(&mut self) {
        if self.edit.is_invalid() {
            return;
        }
        // SAFETY: the EDIT is live.
        unsafe {
            let _ = EnableWindow(
                self.edit,
                (!self.running || self.composer_open) && !self.transfer_mode.is_delete(),
            );
        }
        self.update_edit_position();
        self.update_search_edit_position();
    }

    fn rebuild_edit_brush(&mut self) {
        if !self.edit_brush.is_invalid() {
            // SAFETY: the brush was created by CreateSolidBrush and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.edit_brush.0));
            }
            self.edit_brush = HBRUSH::default();
        }
        if !self.sunken_edit_brush.is_invalid() {
            // SAFETY: the brush was created by CreateSolidBrush and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.sunken_edit_brush.0));
            }
            self.sunken_edit_brush = HBRUSH::default();
        }
        let background = if self.high_contrast {
            // SAFETY: GetSysColor has no preconditions.
            COLORREF(unsafe { GetSysColor(COLOR_WINDOW) })
        } else if self.is_dark() {
            to_color_ref(theme::dark::K_SURFACE)
        } else {
            to_color_ref(theme::K_SURFACE)
        };
        let sunken_bg = if self.high_contrast {
            COLORREF(unsafe { GetSysColor(COLOR_WINDOW) })
        } else if self.is_dark() {
            to_color_ref(theme::dark::K_SURFACE_SUNKEN)
        } else {
            to_color_ref(theme::K_SURFACE_SUNKEN)
        };
        // SAFETY: CreateSolidBrush allocates a GDI object owned by this window.
        self.edit_brush = unsafe { CreateSolidBrush(background) };
        self.sunken_edit_brush = unsafe { CreateSolidBrush(sunken_bg) };
    }

    fn refresh_accessibility_settings(&mut self) {
        let high_contrast = query_high_contrast_enabled();
        let reduced_motion = query_reduced_motion();
        let high_contrast_changed = high_contrast != self.high_contrast;
        self.high_contrast = high_contrast;
        self.reduced_motion = reduced_motion;

        if high_contrast_changed {
            // Brushes are cached per render target; drop them once so the next frame rebuilds
            // against the system high-contrast colors (contract 5.4).
            self.renderer.release_device_resources();
            self.rebuild_edit_brush();
            self.invalidate();
        }
        if self.reduced_motion {
            self.stop_motion();
            self.snap_progress();
            self.invalidate();
        }
    }

    fn read_edit_destination(&mut self) {
        if self.edit.is_invalid() {
            return;
        }
        // SAFETY: the EDIT is live; the length query only reads.
        let length = unsafe { GetWindowTextLengthW(self.edit) }.max(0) as usize;
        let mut updated = String::new();
        if length > 0 {
            let mut buffer = vec![0u16; length + 1];
            // SAFETY: the EDIT is live and the buffer is large enough.
            let written = unsafe { GetWindowTextW(self.edit, &mut buffer) }.max(0) as usize;
            updated = String::from_utf16_lossy(&buffer[..written.min(length)]);
        }
        if self.running && self.composer_open {
            if updated != self.composer_draft_destination {
                self.composer_draft_destination = updated;
            }
            return;
        }
        // Only a real edit clears the validation state; OnPaint also calls this every frame.
        if updated != self.destination {
            self.destination = updated;
            self.destination_invalid = false;
            self.destination_error.clear();
        }
    }

    // ---- Entry state -------------------------------------------------------------------------

    fn build_entry_index(&mut self) {
        self.item_id_to_entry.clear();
        self.entry_counters = vec![EntryCounters::default(); self.entries.len()];
        self.entry_states = vec![ItemState::Pending; self.entries.len()];
        for (entry_index, ids) in self.entry_item_ids.iter().enumerate() {
            if entry_index >= self.entry_counters.len() {
                break;
            }
            for id in ids {
                self.item_id_to_entry.insert(*id, entry_index);
                let state = self
                    .item_states
                    .get(id)
                    .copied()
                    .unwrap_or(ItemState::Pending);
                self.entry_counters[entry_index].adjust(state, 1);
            }
        }
        for entry_index in 0..self.entry_counters.len() {
            self.entry_states[entry_index] = self.entry_counters[entry_index].aggregate();
        }
    }

    fn apply_item_state_to_entry(&mut self, id: u64, previous: ItemState, new_state: ItemState) {
        let Some(&entry_index) = self.item_id_to_entry.get(&id) else {
            return;
        };
        if entry_index >= self.entry_counters.len() {
            return;
        }
        let counters = &mut self.entry_counters[entry_index];
        counters.adjust(previous, -1);
        counters.adjust(new_state, 1);
        self.entry_states[entry_index] = counters.aggregate();
    }

    fn recompute_entry_states(&mut self) {
        self.build_entry_index();
        self.recompute_filtered_indices();
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: the window is live.
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, BOOL(0));
            }
        }
    }

    // ---- Model operations --------------------------------------------------------------------

    fn add_files_dialog(&mut self) {
        let paths = dialogs::browse_for_files(self.hwnd);
        if !paths.is_empty() {
            self.add_paths(&paths);
        }
    }

    fn add_folder_dialog(&mut self) {
        let paths = dialogs::browse_for_folders(self.hwnd);
        if !paths.is_empty() {
            self.add_paths(&paths);
        }
    }

    fn add_paths(&mut self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        if self.running {
            if !self.composer_open {
                return;
            }
            for raw_path in paths {
                let path = path_utils::normalize_path(&trim_copy(raw_path), false);
                if path.is_empty() {
                    continue;
                }
                let key = path_key(&path);
                if self.composer_draft_entries.iter().any(|e| path_key(&e.path) == key) {
                    continue;
                }
                let is_ftp = path_utils::is_remote_url(&path);
                let (is_directory, size) = if is_ftp {
                    let last_seg = path_utils::get_file_name(&path);
                    let is_dir = path.ends_with('/') || last_seg.is_empty() || !last_seg.contains('.');
                    (is_dir, 0)
                } else if path_utils::directory_exists(&path) {
                    (true, 0)
                } else if path_utils::file_exists(&path) {
                    (false, path_utils::get_file_size(&path))
                } else {
                    continue;
                };
                self.composer_draft_entries.push(SourceEntry {
                    path,
                    is_directory,
                    size,
                    selected: false,
                });
            }
            self.compute_layout_internal();
            self.invalidate();
            return;
        }
        self.capture_undo_snapshot();
        if self.entry_keys.len() != self.entries.len() {
            self.entry_keys.clear();
            for entry in &self.entries {
                self.entry_keys.insert(path_key(&entry.path));
            }
        }

        let mut added = false;
        for raw_path in paths {
            let path = trim_copy(raw_path);
            if path.is_empty() {
                continue;
            }
            // CLI/Explorer may hand us relative paths; the engine requires absolute ones.
            let path = path_utils::normalize_path(&path, false);
            if path.is_empty() {
                continue;
            }
            let key = path_key(&path);
            // Hash-set duplicate check keeps a large drop O(n) instead of O(n^2) (UI-12).
            if !self.entry_keys.insert(key.clone()) {
                continue;
            }
            let is_ftp = path_utils::is_remote_url(&path);
            let (is_directory, size) = if is_ftp {
                let last_seg = path_utils::get_file_name(&path);
                let is_dir = path.ends_with('/') || last_seg.is_empty() || !last_seg.contains('.');
                (is_dir, 0)
            } else if path_utils::directory_exists(&path) {
                (true, 0)
            } else if path_utils::file_exists(&path) {
                (false, path_utils::get_file_size(&path))
            } else {
                self.entry_keys.remove(&key);
                continue;
            };
            self.entries.push(SourceEntry {
                path,
                is_directory,
                size,
                selected: false,
            });
            self.entry_item_ids.push(Vec::new());
            added = true;
        }

        if added {
            if is_terminal_state(self.engine_state) {
                self.engine_state = EngineState::Idle;
                self.last_failure_reason.clear();
                self.last_failed_sources.clear();
                self.active_error_expanded = false;
            }
            self.recompute_entry_states();
            self.compute_layout_internal();
            self.update_menu_state();
            self.invalidate();
        }
    }

    fn remove_selected(&mut self) {
        if self.running {
            if self.composer_open && !self.composer_draft_entries.is_empty() {
                self.composer_draft_entries.retain(|e| !e.selected);
                self.compute_layout_internal();
                self.invalidate();
            }
            return;
        }
        if self.entries.is_empty() {
            return;
        }
        self.capture_undo_snapshot();
        if !self.reduced_motion && !self.self_test_mode {
            for (index, entry) in self.entries.iter().enumerate() {
                if entry.selected {
                    let vis_row = index as i32 - self.scroll_offset;
                    if vis_row >= 0 && vis_row < 32 {
                        self.removing_rows.push(crate::ui::renderer::RemovingRowAnim {
                            name: leaf_name(&entry.path),
                            size_text: if entry.size > 0 {
                                format_bytes_for_ui(entry.size)
                            } else {
                                String::new()
                            },
                            is_directory: entry.is_directory,
                            visual_row: vis_row,
                            t: 0.0,
                        });
                    }
                }
            }
            if !self.removing_rows.is_empty() {
                self.start_motion(520);
            }
        }
        let mut kept_entries = Vec::with_capacity(self.entries.len());
        let mut kept_ids = Vec::with_capacity(self.entries.len());
        for (index, entry) in self.entries.drain(..).enumerate() {
            if entry.selected {
                continue;
            }
            kept_entries.push(entry);
            kept_ids.push(self.entry_item_ids.get(index).cloned().unwrap_or_default());
        }
        self.entries = kept_entries;
        self.entry_item_ids = kept_ids;
        self.selection_anchor = -1;
        self.entry_keys.clear();
        for entry in &self.entries {
            self.entry_keys.insert(path_key(&entry.path));
        }
        self.recompute_entry_states();
        self.compute_layout_internal();
        self.update_menu_state();
        self.invalidate();
    }

    fn clear_entries(&mut self) {
        if self.running {
            if self.composer_open && !self.composer_draft_entries.is_empty() {
                self.composer_draft_entries.clear();
                self.compute_layout_internal();
                self.invalidate();
            }
            return;
        }
        if self.entries.is_empty() {
            return;
        }
        if !self.reduced_motion && !self.self_test_mode && !self.clear_anim_active {
            self.clear_anim_active = true;
            self.clear_anim_t = 0.0;
            self.start_motion(520);
            self.invalidate();
            return;
        }
        self.commit_clear_entries();
    }

    fn commit_clear_entries(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        self.capture_undo_snapshot();
        self.entries.clear();
        self.entry_keys.clear();
        self.entry_item_ids.clear();
        self.entry_states.clear();
        self.entry_counters.clear();
        self.item_id_to_entry.clear();
        self.item_states.clear();
        self.selection_anchor = -1;
        self.scroll_offset = 0;
        self.progress = CopyProgress::default();
        self.has_progress = false;
        self.result_text.clear();
        self.last_failure_reason.clear();
        self.last_failed_sources.clear();
        self.active_error_expanded = false;
        self.engine_state = EngineState::Idle;
        self.destination_error.clear();
        self.snap_progress();
        self.recompute_entry_states();
        self.compute_layout_internal();
        self.update_menu_state();
        self.invalidate();
    }

    fn browse_destination(&mut self) -> bool {
        if self.running && !self.composer_open {
            return false;
        }
        if self.running && self.composer_open {
            if let Some(path) = dialogs::browse_for_folder(self.hwnd) {
                self.composer_draft_destination = path.clone();
                if !self.edit.is_invalid() {
                    let wide = to_wide(&path);
                    unsafe {
                        let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                    }
                }
                self.invalidate();
                return true;
            }
            return false;
        }
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
        if shift && !self.self_test_mode {
            self.open_ftp_dialog(true);
            return true;
        }
        if let Some(path) = dialogs::browse_for_folder(self.hwnd) {
            self.capture_undo_snapshot();
            if !self.edit.is_invalid() {
                let wide = to_wide(&path);
                // SAFETY: the EDIT and string are live.
                unsafe {
                    let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                }
            }
            // EN_CHANGE updates `destination`; force it in case the text was identical.
            self.destination = path;
            self.destination_invalid = false;
            self.destination_error.clear();
            self.invalidate();
            return true;
        }
        false
    }

    /// Single Source of Truth for the active job lifecycle state shown across Hero Card, Queue, and Footer.
    pub fn current_job_status(&self) -> JobStatus {
        if self.waiting_for_slot || self.scanning {
            return JobStatus::Queued;
        }
        if self.running {
            return if self.paused {
                JobStatus::Paused
            } else {
                JobStatus::Running
            };
        }
        match self.engine_state {
            EngineState::Failed => {
                let reason = if !self.last_failure_reason.trim().is_empty() {
                    self.last_failure_reason.clone()
                } else if !self.result_text.trim().is_empty() && looks_like_error(&self.result_text) {
                    self.result_text.clone()
                } else {
                    crate::ui::i18n::tf("fluent.active.status_failed").to_owned()
                };
                let failed_items = if !self.last_failed_sources.is_empty() {
                    self.last_failed_sources.clone()
                } else {
                    self.entries.iter().map(|e| e.path.clone()).collect()
                };
                JobStatus::Failed {
                    reason,
                    failed_items,
                }
            }
            EngineState::Completed if self.progress.failed_files > 0 => {
                let reason = if !self.last_failure_reason.trim().is_empty() {
                    self.last_failure_reason.clone()
                } else {
                    crate::ui::i18n::fill_template(
                        crate::ui::i18n::t("ui.failed_count"),
                        &[&self.progress.failed_files.to_string()],
                    )
                };
                let failed_items = if !self.last_failed_sources.is_empty() {
                    self.last_failed_sources.clone()
                } else {
                    self.entries.iter().map(|e| e.path.clone()).collect()
                };
                JobStatus::Failed {
                    reason,
                    failed_items,
                }
            }
            EngineState::Completed => JobStatus::Completed,
            EngineState::Cancelled => JobStatus::Canceled,
            _ => JobStatus::Queued,
        }
    }

    fn failure_troubleshooting_hint(&self, reason: &str) -> String {
        let lower = reason.to_ascii_lowercase();
        let is_access_denied = reason.contains("存取被拒")
            || reason.contains("拒絕存取")
            || lower.contains("access is denied")
            || lower.contains("permission")
            || lower.contains("os error 5")
            || lower.contains("(5)")
            || self.destination.starts_with(r"\\")
            || self.entries.iter().any(|e| e.path.starts_with(r"\\"));
        if is_access_denied {
            crate::ui::i18n::tf("fluent.active.access_denied_hint").to_owned()
        } else {
            String::new()
        }
    }

    fn current_policy(&self) -> ConflictPolicy {
        match self.policy_index {
            1 => ConflictPolicy::Skip,
            2 => ConflictPolicy::Rename,
            _ => match self.settings.default_conflict_policy {
                ConflictPolicy::OverwriteIfOlderOrDiff => ConflictPolicy::OverwriteIfOlderOrDiff,
                ConflictPolicy::Ask => ConflictPolicy::Ask,
                _ => ConflictPolicy::Overwrite,
            },
        }
    }

    fn retry_failed_items(&mut self) {
        if self.running || self.last_failed_sources.is_empty() {
            return;
        }
        let failed = std::mem::take(&mut self.last_failed_sources);
        self.clear_entries();
        self.add_paths(&failed);
        if !self.entries.is_empty() {
            self.start_operation(self.current_kind);
        }
    }

    fn enqueue_transfer_batch(
        &mut self,
        sources: Vec<String>,
        destination: String,
        kind: JobKind,
        mode: TransferMode,
    ) {
        if sources.is_empty() {
            return;
        }
        let first_is_dir = sources
            .first()
            .map(|p| !path_utils::is_remote_url(p) && path_utils::directory_exists(p))
            .unwrap_or(false);
        if !self.running {
            let batch = PendingTransferBatch {
                id: self.next_batch_id,
                sources,
                destination,
                kind,
                mode,
                first_is_dir,
            };
            self.next_batch_id = self.next_batch_id.saturating_add(1);
            self.start_pending_batch(batch);
            return;
        }
        let id = self.next_batch_id;
        self.next_batch_id = self.next_batch_id.saturating_add(1);
        self.pending_batches.push_back(PendingTransferBatch {
            id,
            sources,
            destination,
            kind,
            mode,
            first_is_dir,
        });
        self.navigate_to(TAB_TRANSFERS);
        self.invalidate();
    }

    fn start_pending_batch(&mut self, batch: PendingTransferBatch) {
        self.clear_entries();
        self.add_paths(&batch.sources);
        if !batch.destination.is_empty() {
            self.set_destination(&batch.destination);
        }
        self.transfer_mode = batch.mode;
        self.set_transfer_kind(batch.kind);
        self.confirmed_in_app = true;
        self.start_operation(batch.kind);
    }

    fn start_operation(&mut self, kind: JobKind) {
        if self.running {
            return;
        }
        let kind = if self.transfer_mode.is_move() {
            JobKind::Move
        } else {
            kind
        };
        let is_delete_mode = self.transfer_mode.is_delete();
        let is_verify_mode = self.transfer_mode.is_verify();
        if !is_delete_mode {
            self.read_edit_destination();
        }
        if self.entries.is_empty() {
            self.show_info(if is_delete_mode {
                "Add at least one file or folder to delete first."
            } else if is_verify_mode {
                "Add at least one file or folder to verify first."
            } else {
                "Add at least one file or folder first."
            });
            return;
        }
        let mut destination = trim_copy(&self.destination);
        // Every remote scheme the UI can produce now has a transport (FTP/FTPS, WebDAV/WebDAVS,
        // SFTP v3, NFSv3), so there is no scheme to reject up front: `is_transferable_remote`
        // routes remote URLs to the engine, and unknown strings are treated as local paths.
        let mut normalized_destination = String::new();
        let mut dest_is_remote = false;
        if !is_delete_mode {
            if destination.is_empty() {
                if !is_verify_mode {
                    if self.self_test_mode || self.unattended {
                        self.destination_invalid = true;
                        self.destination_error = "Choose a destination folder.".to_owned();
                        self.update_menu_state();
                        self.invalidate();
                        return;
                    }
                    // Open the Windows folder picker directly so pressing Start without a
                    // destination lets the user choose one immediately without extra popups.
                    if let Some(picked) = dialogs::browse_for_folder(self.hwnd) {
                        let trimmed = trim_copy(&picked);
                        if !trimmed.is_empty() {
                            self.set_destination(&trimmed);
                            destination = trimmed;
                        } else {
                            return;
                        }
                    } else {
                        return;
                    }
                }
            }
            if !destination.is_empty() {
                normalized_destination = path_utils::normalize_path(&destination, false);
                dest_is_remote = path_utils::is_remote_url(&normalized_destination);
                if !dest_is_remote {
                    if path_utils::file_exists(&normalized_destination) {
                        self.destination_invalid = true;
                        self.destination_error = "The destination is a file, not a folder.".to_owned();
                        self.update_menu_state();
                        self.invalidate();
                        self.show_info("The destination path is an existing file, not a folder.");
                        return;
                    }
                    if !is_verify_mode && !path_utils::ensure_directory_exists(&normalized_destination) {
                        self.destination_invalid = true;
                        self.destination_error = "The destination folder could not be created.".to_owned();
                        self.update_menu_state();
                        self.invalidate();
                        self.show_info("The destination folder could not be created.");
                        return;
                    }
                }
            }
            self.destination_invalid = false;
            self.destination_error.clear();
        }

        let ctrl_down = self.settings.ctrl_execute_confirm
            && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        // `--no-confirm` (Integration → "Don't confirm in Copy(drag&drop) / Move / Paste")
        // suppresses the confirmation prompts; `--confirm` ("Confirm every time") forces one even
        // when the saved settings would skip it.
        if (self.settings.confirm_before_execute || ctrl_down || self.cli_confirm_every_time)
            && !self.self_test_mode
            && !self.unattended
            && !is_delete_mode
            && !self.cli_no_confirm_ops
            && !self.confirmed_in_app
        {
            let prompt = format!(
                "{} [{}]",
                crate::ui::i18n::t("ui.confirm_execute_prompt"),
                Self::transfer_mode_display_name(self.transfer_mode)
            );
            self.modal_confirm_prompt = prompt;
            self.pending_confirm_kind = Some(kind);
            self.open_fluent_modal(crate::ui::renderer::FluentModalKind::ConfirmTransfer);
            return;
        }

        if kind == JobKind::Move
            && self.settings.confirm_on_move
            && !self.self_test_mode
            && !self.unattended
            && !self.cli_no_confirm_ops
        {
            let title = crate::ui::i18n::t("ui.app_name");
            let prompt = crate::ui::i18n::t("ui.confirm_move_prompt");
            if !dialogs::confirm(
                self.hwnd,
                if title.is_empty() { "SuperCopy" } else { &title },
                if prompt.is_empty() { "Are you sure you want to move the selected item(s)?" } else { &prompt },
            ) {
                return;
            }
        }

        if is_delete_mode
            && self.settings.confirm_on_sync_delete
            && !self.self_test_mode
            && !self.unattended
            && !self.cli_no_confirm_del
        {
            let title = crate::ui::i18n::t("ui.app_name");
            let prompt = crate::ui::i18n::t("ui.confirm_delete_prompt");
            if !dialogs::confirm(
                self.hwnd,
                if title.is_empty() { "SuperCopy" } else { &title },
                if prompt.is_empty() {
                    "Transfer mode [Delete all] will permanently delete all selected source files and directories.\n\nAre you sure you want to continue?"
                } else {
                    &prompt
                },
            ) {
                return;
            }
        } else if self.transfer_mode.is_sync()
            && self.settings.confirm_on_sync_delete
            && !self.self_test_mode
            && !self.unattended
        {
            let title = crate::ui::i18n::t("ui.app_name");
            let prompt = format!(
                "Transfer mode [{}] may overwrite or delete files in the destination.\n\nAre you sure you want to continue?",
                Self::transfer_mode_display_name(self.transfer_mode)
            );
            if !dialogs::confirm(
                self.hwnd,
                if title.is_empty() { "SuperCopy" } else { &title },
                &prompt,
            ) {
                return;
            }
        }

        // Cross-process run coordination (`maxProcs` / `noWaitProcs`): take a per-user run slot
        // before the scan/transfer. A busy limit waits here (pumping messages) unless
        // "Don't wait for other running SuperCopy to finish" is on; the slot is held until the run
        // reaches a terminal state (see `release_run_slot`).
        if !self.acquire_run_slot() {
            return;
        }

        let filter = FileFilter::from_settings(&self.settings);
        let request = ScanRequest {
            entries: self
                .entries
                .iter()
                .map(|entry| ScanEntry {
                    path: entry.path.clone(),
                    is_directory: entry.is_directory,
                    size: entry.size,
                })
                .collect(),
            normalized_destination: normalized_destination.clone(),
            kind,
            transfer_mode: self.transfer_mode,
            filter,
            symlink_policy: self.settings.symlink_policy,
            large_fetch: self.settings.large_fetch,
        };
        let pending = PendingScan {
            normalized_destination,
            dest_is_remote,
            is_delete_mode,
            is_verify_mode,
            entry_count: self.entries.len(),
        };
        // The run is committed (validation, confirmations and the run slot all passed), so the
        // composer hands over to the Transfers progress view.
        let was_composer = self.composer_open;
        self.set_composer_open(false);
        if was_composer {
            self.navigate_to(TAB_TRANSFERS);
        }
        self.start_scan(request, pending);
    }

    /// Takes a cross-process run slot according to `maxProcs` / `noWaitProcs`.
    ///
    /// Returns false only when the user cancelled the wait (the run must not start). A busy limit
    /// waits with a message pump so the window stays responsive and Cancel/Close still work; a
    /// missing coordination object degrades to "no limit" with a status note instead of blocking.
    fn acquire_run_slot(&mut self) -> bool {
        self.release_run_slot();
        let limit = limit_for_run(
            self.settings.max_procs,
            self.settings.no_wait_procs,
            self.self_test_mode,
        );
        let (slots_limit, no_wait) = match limit {
            RunLimit::Unlimited => return true,
            RunLimit::Limited { slots, no_wait } => (slots, no_wait),
        };
        let slots = match RunSlots::open(slots_limit) {
            Ok(slots) => slots,
            Err(error) => {
                crate::platform::console::log_event("INSTANCE", &error);
                self.set_status_text(
                    "Cross-instance run limiting is unavailable; starting without it.",
                );
                return true;
            }
        };

        let mut outcome = slots.try_acquire();
        if matches!(outcome, SlotOutcome::Busy) && !no_wait {
            // Wait for another instance to finish. `running` enables the Cancel button and keeps
            // the source list/settings frozen; the pump keeps the window painting.
            let cancel = Arc::new(AtomicBool::new(false));
            self.slot_wait_cancel = Some(Arc::clone(&cancel));
            self.waiting_for_slot = true;
            self.running = true;
            self.paused = false;
            self.engine_state = EngineState::Idle;
            let active = slots.active_runs(None);
            let waiting = format!(
                "Waiting for a free SuperCopy run slot ({active} of {} in use, maxProcs = {}).",
                slots.limit(),
                self.settings.max_procs
            );
            self.result_text = waiting;
            self.update_tray_text();
            self.update_menu_state();
            self.compute_layout_internal();
            self.invalidate();

            let hwnd = self.hwnd;
            let pump_cancel = Arc::clone(&cancel);
            let mut pump = move || {
                pump_messages_for_instance_wait();
                // SAFETY: querying the window is always safe; a destroyed window ends the wait.
                if !unsafe { IsWindow(hwnd) }.as_bool() {
                    pump_cancel.store(true, Ordering::Release);
                }
            };
            outcome = slots.wait_acquire(&cancel, &mut pump);

            self.waiting_for_slot = false;
            self.slot_wait_cancel = None;
            self.running = false;
            // The window may have been closed while the pump dispatched messages.
            if !unsafe { IsWindow(self.hwnd) }.as_bool() {
                return false;
            }
            match outcome {
                SlotOutcome::Acquired(slot) => {
                    self.run_slot = Some(slot);
                    self.result_text.clear();
                    true
                }
                _ => {
                    self.engine_state = EngineState::Cancelled;
                    self.result_text = "Transfer cancelled.".to_owned();
                    self.snap_progress();
                    self.update_tray_text();
                    self.update_menu_state();
                    self.compute_layout_internal();
                    self.invalidate();
                    false
                }
            }
        } else {
            match outcome {
                SlotOutcome::Acquired(slot) => {
                    self.run_slot = Some(slot);
                }
                SlotOutcome::Busy if no_wait => {
                    // Documented meaning of `noWaitProcs`: start now even though every slot is
                    // busy (this instance can exceed the cap and is not counted while uncounted).
                    self.set_status_text(
                        "Starting without a free run slot (\"Don't wait for other running SuperCopy to finish\" is on).",
                    );
                }
                SlotOutcome::Unavailable => {
                    crate::platform::console::log_event(
                        "INSTANCE",
                        "run-slot coordination unavailable; starting without a slot",
                    );
                }
                // Unlimited/Busy (waited path)/Acquired handled above.
                _ => {}
            }
            true
        }
    }

    /// Releases the cross-process run slot (idempotent; safe on any terminal/abort path).
    fn release_run_slot(&mut self) {
        self.run_slot = None;
    }

    /// Starts the off-thread job build (directory scan + remote listing).
    ///
    /// The message pump stays responsive: `MSG_SCAN_PROGRESS` updates the status text and
    /// `MSG_SCAN_FINISHED` starts the engine (see [`Self::start_scanned_run`]) or reports the
    /// cancelled/failed run. The engine API is unchanged: it is still started with a complete
    /// item list, only that list is now built off the UI thread.
    fn start_scan(&mut self, request: ScanRequest, pending: PendingScan) {
        if self.running {
            return;
        }

        // Join the previous run's engine without blocking the UI thread (`HZ-4`), and bump the
        // snapshot generation so stale progress/item messages from an earlier run cannot leak.
        if let Some(mut engine) = self.engine.take() {
            if engine.wait_for(Duration::from_millis(0)) {
                self.engine = Some(engine);
            } else {
                engine.set_progress_callback(None);
                engine.set_item_status_callback(None);
                engine.set_conflict_callback(None);
                engine.set_state_change_callback(None);
                engine.cancel();
                std::thread::Builder::new()
                    .name("supercopy-engine-reaper".to_owned())
                    .spawn(move || {
                        engine.wait();
                    })
                    .ok();
                self.engine = None;
                self.ensure_engine();
            }
        }
        self.cancel_pending = false;
        self.snapshot.run_generation.fetch_add(1, Ordering::AcqRel);
        {
            let mut state = self.snapshot.lock();
            state.has_pending_progress = false;
            state.has_pending_state = false;
            state.pending_items.clear();
        }
        self.snapshot.progress_posted.store(false, Ordering::Release);
        self.snapshot.state_posted.store(false, Ordering::Release);
        self.snapshot.items_posted.store(false, Ordering::Release);

        // A worker from a previous, already-cancelled build must not post into this one.
        if let Some(previous) = self.scan_worker.take() {
            previous.set_torn_down();
        }

        self.scanning = true;
        self.running = true;
        self.paused = false;
        self.engine_state = EngineState::Scanning;
        self.pending_scan = Some(pending);
        self.entry_item_ids = vec![Vec::new(); self.entries.len()];
        self.item_states.clear();
        self.progress = CopyProgress::default();
        self.has_progress = false;
        self.result_text = crate::ui::i18n::t("ui.state.listing").to_owned();
        self.current_kind = request.kind;
        self.mode_index = if request.kind == JobKind::Move { 1 } else { 0 };
        // SAFETY: GetTickCount64 has no preconditions.
        self.run_start_tick = unsafe { GetTickCount64() };
        self.last_elapsed_seconds = 0;
        self.display_progress = 0.0;
        self.start_motion(240);

        match ScanWorker::start_with_target(request, self.hwnd.0 as usize) {
            Ok(worker) => {
                self.scan_worker = Some(worker);
                if !self.hwnd.is_invalid() {
                    // Keep a lightweight 200ms fallback timer alive while scanning so a dropped
                    // `MSG_SCAN_FINISHED` still recovers even when `reduced_motion` is enabled.
                    unsafe {
                        let _ = SetTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID, 200, None);
                    }
                }
            }
            Err(error) => {
                self.fail_scan(error);
                return;
            }
        }

        self.update_tray_text();
        self.update_edit_chrome();
        self.update_menu_state();
        self.compute_layout_internal();
        self.invalidate();
    }

    /// Idempotent fallback: if `MSG_SCAN_FINISHED` failed to post or was dropped, consume the
    /// completed outcome from shared state once and exit the listing state.
    fn poll_pending_scan_completion(&mut self) -> bool {
        if self.scanning && self.scan_worker.as_ref().is_some_and(ScanWorker::has_outcome) {
            self.on_scan_finished();
            return true;
        }
        false
    }

    /// Incremental listing progress: the item count only, because the transfer counters are not
    /// available until the engine starts. This keeps the window responsive on a huge tree.
    fn on_scan_progress(&mut self, count: u64) {
        if !self.scanning {
            return;
        }
        if let Some(worker) = self.scan_worker.as_ref() {
            worker.note_progress_handled();
        }
        if self.poll_pending_scan_completion() {
            return;
        }
        let listing = crate::ui::i18n::t("ui.state.listing");
        self.result_text = format!("{listing} \u{00B7} {count} item(s)");
        self.update_tray_text();
        self.invalidate();
    }

    /// Applies the completed off-thread build: start the engine, or report cancelled/failed.
    fn on_scan_finished(&mut self) {
        if !self.scanning {
            return;
        }
        let Some(worker) = self.scan_worker.take() else {
            return;
        };
        let Some(outcome) = worker.take_outcome() else {
            // Spurious/early message: keep waiting for the worker's real result.
            self.scan_worker = Some(worker);
            return;
        };
        worker.clear_post_target();
        self.scanning = false;

        if self.closing {
            // The window is closing: never start the engine from a late scan result.
            self.running = false;
            self.paused = false;
            self.pending_scan = None;
            return;
        }

        if outcome.cancelled {
            self.finish_scan_cancelled();
            return;
        }
        if let Some(error) = outcome.error.clone() {
            self.fail_scan(error);
            return;
        }
        let Some(pending) = self.pending_scan.take() else {
            self.fail_scan("Listing finished without a pending transfer.".to_owned());
            return;
        };
        self.start_scanned_run(pending, outcome);
    }

    /// The user cancelled while the off-thread build was running (the existing Cancel path).
    fn finish_scan_cancelled(&mut self) {
        self.running = false;
        self.scanning = false;
        self.paused = false;
        self.pending_scan = None;
        self.release_run_slot();
        self.engine_state = EngineState::Cancelled;
        self.result_text = "Transfer cancelled.".to_owned();
        self.snap_progress();
        self.update_tray_text();
        self.update_menu_state();
        self.compute_layout_internal();
        self.invalidate();
        if self.unattended {
            self.finish_unattended(1, "state=cancelled (the listing was cancelled)");
        }
    }

    /// Reports a scan failure as a failed run (never a silent return to Idle).
    fn fail_scan(&mut self, error: String) {
        let message = crate::core::remote::mask_url_password(&error);
        self.running = false;
        self.scanning = false;
        self.paused = false;
        self.pending_scan = None;
        self.release_run_slot();
        self.engine_state = EngineState::Failed;
        self.result_text = message.clone();
        self.last_failure_reason = message.clone();
        if self.last_failed_sources.is_empty() {
            self.last_failed_sources = self.entries.iter().map(|e| e.path.clone()).collect();
        }
        self.snap_progress();
        self.update_tray_text();
        self.update_menu_state();
        self.compute_layout_internal();
        self.invalidate();
        self.show_info(&error);
        if self.unattended {
            self.finish_unattended(1, &format!("state=failed reason=\"{message}\""));
        }
    }

    /// Starts the engine with the list built off-thread — the tail of the old inline
    /// `start_operation`, now running only after the scan completed.
    fn start_scanned_run(&mut self, pending: PendingScan, outcome: ScanOutcome) {
        let is_delete_mode = pending.is_delete_mode;
        let is_verify_mode = pending.is_verify_mode;
        if !outcome.issues.is_empty() {
            // Follow-policy symlink loops / remote listing problems stop only that branch; the
            // rest of the list is still queued, so report them and continue with the transfer.
            self.show_info(&outcome.issues.join("\n"));
        }
        if outcome.items.is_empty() {
            let empty_message = if is_delete_mode {
                "Nothing to delete: the selected items no longer exist or were excluded by filters."
            } else {
                "Nothing to copy: the selected items no longer exist or were excluded by filters."
            };
            self.running = false;
            self.scanning = false;
            self.paused = false;
            self.engine_state = EngineState::Idle;
            self.pending_scan = None;
            self.release_run_slot();
            self.snap_progress();
            self.result_text = if outcome.issues.is_empty() {
                empty_message.to_owned()
            } else {
                outcome.issues[0]
                    .lines()
                    .next()
                    .unwrap_or(empty_message)
                    .to_owned()
            };
            self.update_tray_text();
            self.update_edit_chrome();
            self.update_menu_state();
            self.compute_layout_internal();
            self.invalidate();
            if outcome.issues.is_empty() && !self.cli_auto_close && !self.cli_no_confirm_ops {
                self.show_info(empty_message);
            }
            if self.unattended {
                self.finish_unattended(1, "state=failed reason=no items to transfer");
                return;
            }
            if outcome.issues.is_empty() {
                let _ = self.maybe_auto_close_after_run(EngineState::Completed);
            }
            return;
        }

        if !is_delete_mode
            && !is_verify_mode
            && self.settings.precheck_disk_space
            && !pending.dest_is_remote
            && !self.self_test_mode
            && !self.simulation_mode
        {
            let total_payload_bytes: u64 = outcome.items.iter().map(|item| item.size).sum();
            if let Err((available, required)) = crate::platform::disk_space::check_disk_space_sufficiency(
                &pending.normalized_destination,
                total_payload_bytes,
            ) {
                let needed_mb = required as f64 / (1024.0 * 1024.0);
                let free_mb = available as f64 / (1024.0 * 1024.0);
                if self.unattended {
                    // A scheduled run cannot ask: fail the run instead of blocking on a dialog.
                    self.fail_scan(format!(
                        "Insufficient free disk space on the destination: required {:.2} MB, available {:.2} MB.",
                        needed_mb, free_mb
                    ));
                    return;
                }
                let title = crate::ui::i18n::t("ui.app_name");
                let msg = format!(
                    "Warning: Insufficient free disk space on destination!\nRequired: {:.2} MB\nAvailable: {:.2} MB\n\nDo you want to continue anyway?",
                    needed_mb, free_mb
                );
                if !dialogs::confirm(
                    self.hwnd,
                    if title.is_empty() { "SuperCopy" } else { &title },
                    &msg,
                ) {
                    self.running = false;
                    self.engine_state = EngineState::Idle;
                    self.pending_scan = None;
                    self.release_run_slot();
                    self.snap_progress();
                    self.update_menu_state();
                    self.compute_layout_internal();
                    self.invalidate();
                    return;
                }
            }
        }

        let mut entry_ids = outcome.entry_ids;
        if entry_ids.len() < pending.entry_count {
            entry_ids.resize(pending.entry_count, Vec::new());
        } else if entry_ids.len() > pending.entry_count {
            entry_ids.truncate(pending.entry_count);
        }
        self.entry_item_ids = entry_ids;
        self.item_states.clear();
        self.item_verified.clear();
        self.item_id_to_source.clear();
        self.last_failed_sources.clear();
        self.last_failure_reason.clear();
        self.active_error_expanded = false;
        for item in &outcome.items {
            self.item_id_to_source.insert(item.id, item.source.clone());
        }
        self.progress = CopyProgress::default();
        self.has_progress = false;
        self.result_text.clear();
        self.paused = false;
        self.engine_state = EngineState::Queued;
        // SAFETY: GetTickCount64 has no preconditions.
        self.run_start_tick = unsafe { GetTickCount64() };
        self.last_elapsed_seconds = 0;
        self.display_progress = 0.0;
        self.stop_motion();
        self.build_entry_index();

        let mut options = self.options.clone();
        options.conflict = self.current_policy();
        options.workers = self.worker_setting;
        options.retry_count = self.settings.retry_count;
        options.retry_delay_ms = self.settings.retry_delay_ms;
        options.transfer_mode = self.transfer_mode;
        options.direct_io = self.settings.direct_io_enabled;
        options.direct_io_threshold_bytes = self.settings.direct_io_threshold_bytes;
        options.write_through = self.settings.write_through;
        options.speed_limit_bytes_per_sec = self.settings.speed_limit_bytes_per_sec;
        options.preserve_ads = self.settings.preserve_ads;
        options.force_overwrite_readonly = self.settings.force_overwrite_readonly;
        options.symlink_policy = self.settings.symlink_policy;
        options.dry_run = self.simulation_mode;
        options.non_stop = self.settings.non_stop;
        options.hdd_mode = crate::platform::topology::HddMode::parse(&self.settings.hdd_mode);
        options.rename_template = self.settings.rename_template.clone();
        options.enable_block_cloning = self.settings.enable_block_cloning;
        options.at_verify_error = crate::core::types::VerifyErrorAction::parse(&self.settings.at_verify_error);
        options.low_io = self.settings.low_io;
        options.prevent_sleep = self.settings.prevent_sleep;
        options.wipe_and_delete = self.settings.wipe_and_delete;
        options.skip_empty_dirs = self.settings.skip_empty_dirs;
        options.serial_move = self.settings.serial_move;
        options.sync_delete_first = self.settings.sync_delete_first;
        // The engine prunes the destination only with explicit confirmation. This point is only
        // reached after the confirm dialogs above, so an interactive run is confirmed; an
        // unattended run (scheduled job, `/job=` start) has no dialog and must never prune.
        options.sync_delete_confirmed = !self.unattended && !self.self_test_mode;
        options.scan_had_issues = !outcome.issues.is_empty();
        options.sync_filter = Some(FileFilter::from_settings(&self.settings));
        options.preallocate_space = self.settings.preallocate_space;
        options.timestamp_tolerance_ms = self.settings.timestamp_tolerance_ms;
        options.dst_grace = self.settings.dst_grace;
        options.dst_mode = self.settings.dst_mode as u8;
        options.hash_algo = crate::core::hash::HashAlgo::parse(&self.settings.hash_algo);
        options.verify_perfect = self.settings.verify_perfect;
        options.timestamp_1980_until_verified = self.settings.timestamp_1980_until_verified;
        options.resume_1980 = self.settings.resume_1980;
        options.add_verify_info = self.settings.add_verify_info;
        options.log_src_hash = self.settings.log_src_hash;
        options.rate_includes_verify = self.settings.rate_includes_verify;
        options.io_unit_bytes = self.settings.io_unit_mb as usize * 1024 * 1024;
        options.overlap_io_num = self.settings.overlap_io_num;
        options.no_overlap_removable = self.settings.no_overlap_removable;
        options.cpu_affinity = crate::core::types::CpuAffinity::parse(&self.settings.cpu_affinity);
        options.max_procs = self.settings.max_procs;
        options.no_wait_procs = self.settings.no_wait_procs;
        options.parallel_drives = self.settings.parallel_drives.clone();
        options.drive_groups = self.settings.drive_groups.clone();
        options.unc_policy = self.settings.unc_policy as u8;
        options.shared_open_dest = self.settings.shared_open_dest;
        options.reproduce_hardlink = self.settings.reproduce_hardlink;
        options.modified_name_same_dir = self.settings.modified_name_same_dir;
        options.move_size_date = self.settings.move_size_date;
        options.move_verify = self.settings.move_verify;
        options.delete_dirs_with_filter = self.settings.delete_dirs_with_filter;
        options.nsa_wipe = self.settings.nsa_wipe;
        options.error_log = self.settings.error_log_enabled;
        options.log_acl_errors = self.settings.log_acl_errors;
        options.log_ads_errors = self.settings.log_ads_errors;
        options.file_log_path = self.settings.effective_log_path();
        options.large_fetch = self.settings.large_fetch;
        options.disk_aware_queue = self.settings.disk_aware_queue;

        crate::core::engine::clear_failure_details();
        let started = self
            .engine
            .as_mut()
            .map(|engine| engine.start(&outcome.items, &options))
            .unwrap_or(false);
        if started && self.settings.defender_bypass && crate::platform::security::is_process_elevated() {
            let _ = crate::platform::defender::add_process_exclusion("SuperCopy.exe");
        }
        if !started {
            self.running = false;
            self.engine_state = EngineState::Idle;
            self.result_text = "Engine could not start".to_owned();
            self.release_run_slot();
            self.snap_progress();
            self.show_info("The copy engine could not start.");
            if self.unattended {
                self.finish_unattended(1, "state=failed reason=the copy engine could not start");
            }
        } else {
            self.last_info_update_tick = unsafe { GetTickCount64() };
            self.speed_sampler.reset();
            self.speed_samples.clear();
            // The UI thread owns the single snapshot retry timer while a run is active (N2).
            // SAFETY: the window is live; the timer belongs to this window.
            let timer_span = self.settings.info_update_span_ms.clamp(100, 250);
            unsafe {
                let _ = SetTimer(self.hwnd, SNAPSHOT_RETRY_TIMER_ID, timer_span, None);
            }
            let duration = theme::motion_duration(self.reduced_motion, theme::MOTION_NORMAL_MS);
            self.start_motion(duration);
        }
        self.update_tray_text();
        self.update_edit_chrome();
        self.update_menu_state();
        self.compute_layout_internal();
        self.invalidate();
    }

    fn start_listing_simulation(&mut self) {
        if self.running {
            return;
        }
        self.simulation_mode = true;
        self.start_operation(self.current_kind);
        self.simulation_mode = false;
    }

    fn run_preview_diff_dialog(&mut self) {
        let sources: Vec<String> = self.entries.iter().map(|e| e.path.clone()).collect();
        if sources.is_empty() || self.destination.trim().is_empty() {
            return;
        }
        let preview = crate::core::diff_preview::compute_diff_preview_for_sources(
            &sources,
            &self.destination,
            &self.options,
        );
        let text = preview.format_text(50);
        let display: String = text.chars().take(3500).collect();
        dialogs::show_info(self.hwnd, &display);
    }

    fn run_preflight_dialog(&mut self) {
        let sources: Vec<std::path::PathBuf> = self
            .entries
            .iter()
            .map(|e| std::path::PathBuf::from(&e.path))
            .collect();
        if sources.is_empty() || self.destination.trim().is_empty() {
            return;
        }
        let dest = std::path::PathBuf::from(&self.destination);
        let report = crate::core::preflight::run_preflight_check(&sources, &dest);
        let text = report.format_summary();
        let display: String = text.chars().take(3500).collect();
        dialogs::show_info(self.hwnd, &display);
    }

    fn run_undo_last_dialog(&mut self) {
        let undo_path = self
            .options
            .undo_log_path
            .as_deref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                crate::platform::portable::resolve_data_dir().join("last_undo.log")
            });
        if !undo_path.exists() {
            dialogs::show_info(
                self.hwnd,
                &format!("No undo transaction log found at:\n{}", undo_path.display()),
            );
            return;
        }
        match crate::core::undo::rollback_transaction(&undo_path, false) {
            Ok(report) => {
                let msg = format!(
                    "Undo rollback complete:\nReverted: {}\nSkipped: {}\nErrors: {}",
                    report.reverted,
                    report.skipped,
                    report.errors.len()
                );
                dialogs::show_info(self.hwnd, &msg);
            }
            Err(e) => dialogs::show_error(self.hwnd, &format!("Undo failed: {e}")),
        }
    }

    fn run_manifest_scrub_dialog(&mut self) {
        let dest_str = self.destination.trim().to_string();
        if dest_str.is_empty() {
            return;
        }
        if path_utils::is_remote_url(&dest_str) {
            dialogs::show_info(self.hwnd, crate::ui::i18n::t("manifest.remote_unsupported"));
            return;
        }
        let dest = std::path::PathBuf::from(&dest_str);
        let manifest_path = dest.join(".supercopy.sha256");
        if manifest_path.exists() {
            match crate::core::manifest::scrub_manifest(
                &dest_str,
                &manifest_path,
                None,
                |_, _, _| {},
            ) {
                Ok(report) => {
                    let msg = format!(
                        "Hash manifest verification ({}):\nOK: {}\nCorrupted: {}\nMissing: {}",
                        manifest_path.display(),
                        report.verified_ok,
                        report.corrupted.len(),
                        report.missing.len()
                    );
                    dialogs::show_info(self.hwnd, &msg);
                }
                Err(e) => dialogs::show_error(self.hwnd, &format!("Manifest scrub failed: {e}")),
            }
        } else {
            match crate::core::manifest::create_manifest(
                &dest_str,
                &manifest_path,
                crate::core::hash::HashAlgo::Sha256,
                None,
                |_, _, _| {},
            ) {
                Ok(count) => {
                    dialogs::show_info(
                        self.hwnd,
                        &format!(
                            "Created SHA-256 hash manifest with {count} file(s):\n{}",
                            manifest_path.display()
                        ),
                    );
                }
                Err(e) => dialogs::show_error(self.hwnd, &format!("Manifest creation failed: {e}")),
            }
        }
    }

    fn export_run_report_dialog(&mut self) {
        let data_dir = crate::platform::portable::resolve_data_dir();
        let html_path = data_dir.join("last_run_report.html");
        let csv_path = data_dir.join("last_run_report.csv");
        let entries: Vec<crate::core::report::RunReportEntry> = self
            .entries
            .iter()
            .map(|e| crate::core::report::RunReportEntry {
                source: e.path.clone(),
                destination: self.destination.clone(),
                bytes: e.size,
                status: if self.progress.failed_files > 0 {
                    "CompletedWithErrors".to_string()
                } else {
                    "Queued".to_string()
                },
                sha256: None,
                error: None,
            })
            .collect();
        let report = crate::core::report::RunReport {
            run_id: format!("gui-{}", crate::platform::activation::unix_now()),
            timestamp_utc: format!("{}", crate::platform::activation::unix_now()),
            mode: format!("{:?}", self.options.transfer_mode),
            total_files: self.entries.len() as u64,
            completed_files: self.progress.completed_files,
            failed_files: self.progress.failed_files,
            skipped_files: self.progress.skipped_files,
            total_bytes: self.progress.total_bytes,
            elapsed_ms: 0,
            entries,
        };
        match report.export_html(&html_path).and_then(|_| report.export_csv(&csv_path)) {
            Ok(()) => dialogs::show_info(
                self.hwnd,
                &format!(
                    "Exported run reports:\nHTML: {}\nCSV: {}",
                    html_path.display(),
                    csv_path.display()
                ),
            ),
            Err(e) => dialogs::show_error(self.hwnd, &format!("Report export failed: {e}")),
        }
    }

    fn pause_operation(&mut self) {
        if self.scanning {
            // Pausing only applies to a running transfer; the listing phase has no engine yet.
            return;
        }
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        if !self.running || engine.is_paused() {
            return;
        }
        engine.pause();
        self.paused = true;
        self.last_info_update_tick = 0;
        self.speed_sampler.reset();
        self.speed_samples.clear();
        self.start_motion(240);
        self.update_tray_text();
        self.invalidate();
    }

    fn resume_operation(&mut self) {
        if self.scanning {
            return;
        }
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        if !self.running || !engine.is_paused() {
            return;
        }
        engine.resume();
        self.paused = false;
        self.last_info_update_tick = unsafe { GetTickCount64() };
        self.speed_sampler.reset();
        self.speed_samples.clear();
        self.start_motion(240);
        self.update_tray_text();
        self.invalidate();
    }

    fn cancel_operation(&mut self) {
        if !self.running {
            return;
        }
        // A run still waiting for a cross-process slot is cancelled through its wait flag.
        if let Some(cancel) = self.slot_wait_cancel.as_ref() {
            cancel.store(true, Ordering::Release);
        }
        // The Cancel button covers both phases: the off-thread job build and the running engine.
        if let Some(worker) = self.scan_worker.as_ref() {
            worker.cancel();
        }
        if let Some(engine) = self.engine.as_ref() {
            engine.cancel();
        }
        self.cancel_pending = true;
        self.paused = false;
        self.result_text = crate::ui::i18n::tf("fluent.active.cancelling").to_owned();
        self.update_menu_state();
        self.update_tray_text();
        self.invalidate();
    }

    fn select_row(&mut self, row: i32, control: bool, shift: bool) {
        if self.running && self.composer_open {
            let total = self.composer_draft_entries.len();
            if row < 0 || row as usize >= total {
                return;
            }
            let idx = row as usize;
            if control {
                self.composer_draft_entries[idx].selected = !self.composer_draft_entries[idx].selected;
            } else {
                for e in &mut self.composer_draft_entries {
                    e.selected = false;
                }
                self.composer_draft_entries[idx].selected = true;
            }
            self.invalidate();
            return;
        }
        let total_count = if self.filter_query.is_empty() {
            self.entries.len()
        } else {
            self.filtered_indices.len()
        };
        if row < 0 || row as usize >= total_count {
            return;
        }
        let actual_index = if self.filter_query.is_empty() {
            row as usize
        } else {
            self.filtered_indices[row as usize]
        };

        if shift
            && self.selection_anchor >= 0
            && (self.selection_anchor as usize) < total_count
        {
            let first = self.selection_anchor.min(row) as usize;
            let last = self.selection_anchor.max(row) as usize;
            for entry in &mut self.entries {
                entry.selected = false;
            }
            for index in first..=last {
                let target = if self.filter_query.is_empty() {
                    index
                } else {
                    self.filtered_indices[index]
                };
                self.entries[target].selected = true;
            }
        } else if control {
            let entry = &mut self.entries[actual_index];
            entry.selected = !entry.selected;
            self.selection_anchor = row;
        } else {
            for entry in &mut self.entries {
                entry.selected = false;
            }
            self.entries[actual_index].selected = true;
            self.selection_anchor = row;
        }
        self.update_menu_state();

        // Keep the selected row visible.
        self.compute_layout_internal();
        if row < self.scroll_offset {
            self.scroll_offset = row;
        } else if row >= self.scroll_offset + self.layout.visible_rows {
            self.scroll_offset = row - self.layout.visible_rows + 1;
        }
        self.invalidate();
    }

    fn scroll_to(&mut self, offset: i32) {
        self.compute_layout_internal();
        let max_scroll = (self.entries.len() as i32 - self.layout.visible_rows).max(0);
        let clamped = offset.clamp(0, max_scroll);
        if clamped != self.scroll_offset {
            self.scroll_offset = clamped;
            self.invalidate();
        }
    }

    fn scroll_rail_to(&mut self, offset: f32) {
        self.compute_layout_internal();
        // The rail that is on screen decides the clamp: the composer's when it is open.

        let form = if self.composer_open {
            self.composer_layout.clone()
        } else {
            self.layout.clone()
        };
        let content_bottom = form
            .rail_transfer
            .bottom
            .max(form.rail_options.bottom)
            .max(form.rail_performance.bottom);
        let content_height = content_bottom - form.options_rail.top;
        let viewport_height = theme::height(form.options_rail);
        let maximum = (content_height - viewport_height).max(0.0);
        let clamped = offset.clamp(0.0, maximum);
        if (clamped - self.rail_scroll_offset).abs() > 0.01 {
            self.rail_scroll_offset = clamped;
            self.layout.rail_scroll_offset = clamped;
            self.composer_layout.rail_scroll_offset = clamped;
            self.invalidate();
        }
    }

    fn any_selected(&self) -> bool {
        self.entries.iter().any(|entry| entry.selected)
    }

    // ---- Focus / activation ------------------------------------------------------------------

    /// Tab order of the page that is currently on screen.
    ///
    /// A control is a focus stop only when it is drawn: the composer's legacy controls are not
    /// reachable from the dashboard, and queue rows are stops only when the layout shows them.
    fn build_focus_order(&self, out: &mut [UiHit; FOCUS_ORDER_CAPACITY]) -> usize {
        let mut count = 0usize;
        let mut add = |hit: UiHit| {
            if count < out.len() {
                out[count] = hit;
                count += 1;
            }
        };
        if self.startup_preparing {
            // The startup layer has no interactive controls.
            return 0;
        }
        if self.fluent_sidebar_tab != TAB_SETTINGS {
            add(UiHit::SidebarHamburger);
            add(UiHit::SearchBox);
        }
        add(UiHit::CaptionMinimize);
        add(UiHit::CaptionMaximize);
        add(UiHit::CaptionClose);
        if self.layout.sidebar_visible {
            add(UiHit::SidebarNavTransfers);
            add(UiHit::SidebarNavHistory);
            add(UiHit::SidebarNavSites);
            add(UiHit::SidebarNavLan);
            for index in 0..self.fluent_devices().iter().take(2).count() {
                add(if index == 0 {
                    UiHit::SidebarDevicePc
                } else {
                    UiHit::SidebarDeviceT7
                });
            }
            if !theme::is_empty(self.layout.sidebar_add_mount) {
                add(UiHit::SidebarAddMount);
            }
            if !theme::is_empty(self.layout.sidebar_manage_sites) {
                add(UiHit::SidebarManageSites);
            }
            let total_mounts = self.all_mounts().len();
            for (slot, rect) in self.layout.sidebar_mount_rows.iter().enumerate() {
                if !theme::is_empty(*rect) && self.mount_scroll + slot < total_mounts {
                    add(UiHit::SidebarMount(self.mount_scroll + slot));
                }
            }
            add(UiHit::SidebarSettings);
        }

        if self.composer_open {
            add(UiHit::ComposerClose);
            if !self.running {
                add(UiHit::AddFiles);
                add(UiHit::AddFolder);
                if self.any_selected() {
                    add(UiHit::Remove);
                }
                if !self.entries.is_empty() {
                    add(UiHit::Clear);
                }
                add(UiHit::SwapPaths);
                if !self.transfer_mode.is_delete() {
                    add(UiHit::DestinationField);
                    add(UiHit::Browse);
                }
                if !theme::is_empty(self.composer_layout.options_rail) {
                    add(UiHit::RailModeCopy);
                    add(UiHit::RailPolicyOverwrite);
                    add(UiHit::RailVerify);
                    add(UiHit::RailTimestamps);
                    add(UiHit::RailAttributes);
                    add(UiHit::RailAcl);
                    add(UiHit::RailWorkersMinus);
                    add(UiHit::RailWorkersPlus);
                }
            }
            if !self.entries.is_empty() {
                add(UiHit::List);
            }
            if !self.running
                && !self.entries.is_empty()
                && (self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || (!trim_copy(&self.destination).is_empty()
                        && !self.destination_invalid
                        && self.destination_error.is_empty()))
            {
                add(UiHit::Copy);
            }
            return count;
        }

        if self.fluent_sidebar_tab == TAB_BROWSER {
            let p = self.active_browser_pane();
            let st = &self.browser_panes[p];
            let pl = &self.layout.browser_panes[p];
            let disabled = matches!(
                &st.source,
                Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
            );
            if self.browser_dual_pane {
                let other_st = &self.browser_panes[1 - p];
                let other_disabled = matches!(
                    &other_st.source,
                    Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                    if crate::core::remote::browse::pro_required_reason(site, self.is_pro()).is_some()
                );
                let can_transfer = !self.running
                    && !disabled
                    && !other_disabled
                    && !other_st.path.trim().is_empty()
                    && (!st.selected_set.is_empty() || st.selected >= 0 || !st.path.is_empty());
                if can_transfer {
                    add(UiHit::BrowserDualCopy);
                    add(UiHit::BrowserDualMove);
                }
                add(UiHit::BrowserDualSwap);
            }
            add(UiHit::BrowserEditPath(p));
            add(UiHit::BrowserToggleHidden);
            add(UiHit::BrowserDualToggle);
            if !self.browser_dual_pane {
                add(UiHit::BrowserDestChange);
                if !self.destination.trim().is_empty() {
                    add(UiHit::BrowserDestClear);
                }
                if !disabled {
                    if self.pane_can_go_up(p) {
                        add(UiHit::BrowserUp);
                    }
                    if !st.loading {
                        add(UiHit::BrowserRefresh);
                    }
                    if !st.selected_set.is_empty() || st.selected >= 0 || !st.path.is_empty() {
                        add(UiHit::BrowserAddTransfer);
                    }
                    if !st.path.is_empty() {
                        add(UiHit::BrowserSetDest);
                    }
                }
            } else {
                add(UiHit::BrowserPaneDrivePicker(p));
                if !disabled && self.pane_can_go_up(p) {
                    add(UiHit::BrowserPaneUp(p));
                }
                if !disabled && !st.loading {
                    add(UiHit::BrowserPaneRefresh(p));
                }
            }
            if !disabled && !st.loading && st.error.is_empty() {
                for slot in 0..pl.visible_rows {
                    let idx = st.scroll + slot;
                    if idx < st.entries.len() {
                        add(UiHit::BrowserPaneRow(p, idx));
                    }
                }
            }
            if self.running && !theme::is_empty(self.layout.footer_mini_pause) {
                add(UiHit::FooterMiniPause);
            }
            if !theme::is_empty(self.layout.footer_speed_pill) {
                add(UiHit::FooterSpeedLimit);
            }
            return count;
        }

        if self.console_open {
            add(UiHit::ConsoleDrawerClear);
            add(UiHit::ConsoleDrawerCopy);
            add(UiHit::ConsoleDrawerNative);
            add(UiHit::ConsoleDrawerClose);
        }
        if self.fluent_sidebar_tab == TAB_HISTORY {
            for idx in 0..self.history_rows.len().min(12) {
                add(UiHit::HistoryRow(idx));
            }
            if !theme::is_empty(self.layout.footer_speed_pill) {
                add(UiHit::FooterSpeedLimit);
            }
            return count;
        }
        if self.fluent_sidebar_tab == TAB_REMOTE_SITES {
            for idx in 0..self.saved_mounts_cache.len().min(12) {
                add(UiHit::SiteSelect(idx));
            }
            add(UiHit::SiteNew);
            add(UiHit::SiteTest);
            add(UiHit::SiteSave);
            add(UiHit::SiteDelete);
            return count;
        }
        if self.fluent_sidebar_tab == TAB_LAN_TRANSFER {
            for idx in 0..self.lan_ws.peers.len().min(12) {
                add(UiHit::LanSelectPeer(idx));
            }
            add(UiHit::LanSend);
            add(UiHit::LanShareCode);
            add(UiHit::LanEnterCode);
            add(UiHit::LanPickDest);
            add(UiHit::LanOpenDest);
            return count;
        }

        add(UiHit::NewTransfer);
        if self.entries.is_empty() && !self.running && self.fluent_sidebar_tab == TAB_TRANSFERS {
            add(UiHit::EmptyAddFiles);
            add(UiHit::EmptyAddFolder);
            add(UiHit::EmptyAddRemote);
        }
        if !self.entries.is_empty() {
            if !self.running && !self.last_failed_sources.is_empty() {
                add(UiHit::ActiveRetryFailed);
            }
            if !self.running && !theme::is_empty(self.layout.active_card_error_toggle)
                && !self.failure_troubleshooting_hint(&self.last_failure_reason).is_empty()
                && matches!(self.current_job_status(), JobStatus::Failed { .. })
            {
                add(UiHit::ActiveErrorToggle);
            }
            if !theme::is_empty(self.layout.active_card_graph_toggle) {
                add(UiHit::ActiveGraphToggle);
            }
            add(UiHit::ActivePause);
            add(UiHit::ActiveCancel);
        }
        let queue_rows = self
            .fluent_queue_rows()
            .len()
            .min(self.layout.queue_rows_visible.max(0) as usize);
        for index in 0..queue_rows {
            add(match index {
                0 => UiHit::QueueCancel0,
                1 => UiHit::QueueCancel1,
                _ => UiHit::QueueCancel2,
            });
        }
        if self.running && !theme::is_empty(self.layout.footer_mini_pause) {
            add(UiHit::FooterMiniPause);
        }
        if !theme::is_empty(self.layout.footer_speed_pill) {
            add(UiHit::FooterSpeedLimit);
        }
        count
    }

    fn move_focus(&mut self, forward: bool) {
        let mut order = [UiHit::None; FOCUS_ORDER_CAPACITY];
        let count = self.build_focus_order(&mut order);
        if count == 0 {
            return;
        }
        let mut index = focus_index(&order[..count], self.focused);
        if index < 0 {
            index = if forward { -1 } else { 0 };
        }
        index = if forward {
            (index + 1) % count as i32
        } else {
            (index - 1 + count as i32) % count as i32
        };
        self.focus_hit(order[index as usize]);
    }

    fn focus_hit(&mut self, hit: UiHit) {
        if hit == UiHit::None {
            return;
        }
        self.focused = hit;
        self.focus_visible = true;

        // Compact-mode rail: scroll the focused control into the viewport so its 2+1-DIP focus
        // ring is actually visible (contract 3.9 / 5.3).
        if !theme::is_empty(self.layout.options_rail) {
            let rail_rect = match hit {
                UiHit::RailModeCopy | UiHit::RailModeMove => Some(self.layout.rail_mode),
                UiHit::RailPolicyOverwrite | UiHit::RailPolicySkip | UiHit::RailPolicyRename => {
                    Some(self.layout.rail_policy)
                }
                UiHit::RailVerify => Some(self.layout.rail_verify),
                UiHit::RailTimestamps => Some(self.layout.rail_timestamps),
                UiHit::RailAttributes => Some(self.layout.rail_attributes),
                UiHit::RailAcl => Some(self.layout.rail_acl),
                UiHit::RailWorkersMinus => Some(self.layout.rail_workers_minus),
                UiHit::RailWorkersPlus => Some(self.layout.rail_workers_plus),
                _ => None,
            };
            if let Some(rail_rect) = rail_rect {
                if !theme::is_empty(rail_rect) {
                    let content_bottom = self
                        .layout
                        .rail_transfer
                        .bottom
                        .max(self.layout.rail_options.bottom)
                        .max(self.layout.rail_performance.bottom);
                    let viewport = theme::height(self.layout.options_rail);
                    let maximum =
                        (content_bottom - self.layout.options_rail.top - viewport).max(0.0);
                    let top = rail_rect.top - self.layout.options_rail.top;
                    let bottom = rail_rect.bottom - self.layout.options_rail.top;
                    if top < self.rail_scroll_offset {
                        self.rail_scroll_offset = top;
                    } else if bottom > self.rail_scroll_offset + viewport {
                        self.rail_scroll_offset = bottom - viewport;
                    }
                    self.rail_scroll_offset = self.rail_scroll_offset.clamp(0.0, maximum);
                    self.layout.rail_scroll_offset = self.rail_scroll_offset;

        if !self.settings_view.is_invalid() && self.fluent_sidebar_tab == 2 {
            self.position_settings_view(false);
        }
                }
            }
        }

        if hit == UiHit::DestinationField {
            // SAFETY: the EDIT is live.
            unsafe {
                let _ = SetFocus(self.edit);
            }
        } else {
            // SAFETY: the window is live.
            unsafe {
                if GetFocus() != self.hwnd {
                    let _ = SetFocus(self.hwnd);
                }
            }
            if hit == UiHit::List {
                if self.focused_row < 0 || self.focused_row >= self.entries.len() as i32 {
                    self.focused_row = if self.entries.is_empty() { -1 } else { 0 };
                    for (index, entry) in self.entries.iter().enumerate() {
                        if entry.selected {
                            self.focused_row = index as i32;
                            break;
                        }
                    }
                }
                self.ensure_focused_row_visible();
            }
        }
        self.invalidate();
    }

    fn activate_hit_internal(&mut self, hit: UiHit, row: i32, keyboard: bool) {
        if hit == UiHit::None {
            return;
        }
        if keyboard {
            self.focus_visible = true;
        }
        if hit == UiHit::List {
            if row >= 0 {
                self.focused_row = row;
                // SAFETY: GetKeyState has no preconditions.
                let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                self.select_row(row, control, shift);
            }
            return;
        }
        // The self-drawn caption works in every state, including mid-transfer.
        match hit {
            UiHit::CaptionMinimize => {
                self.post_syscommand(SC_MINIMIZE as usize);
                return;
            }
            UiHit::CaptionMaximize => {
                self.post_syscommand(if self.is_maximized() {
                    SC_RESTORE as usize
                } else {
                    SC_MAXIMIZE as usize
                });
                return;
            }
            UiHit::CaptionClose => {
                // SAFETY: the window is live; the close goes through the normal close path.
                unsafe {
                    let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return;
            }
            UiHit::ComposerClose => {
                self.set_composer_open(false);
                return;
            }
            UiHit::SidebarHamburger => {
                self.set_sidebar_collapsed(!self.sidebar_collapsed);
                return;
            }
            UiHit::AppMenuOverflow => {
                self.open_app_menu();
                return;
            }
            UiHit::SidebarNavHistory => {
                self.navigate_to(TAB_HISTORY);
                return;
            }
            UiHit::SidebarNavTransfers => {
                self.set_composer_open(false);
                self.navigate_to(TAB_TRANSFERS);
                return;
            }
            UiHit::SidebarNavTransfersSub => {
                self.navigate_to(TAB_TRANSFERS);
                self.set_composer_open(true);
                return;
            }
            UiHit::SidebarSettings => {
                self.open_settings();
                return;
            }
            UiHit::SidebarDevicePc | UiHit::SidebarDeviceT7 | UiHit::SidebarDriveCard | UiHit::SidebarDeviceIdx(_) => {
                let devices = self.fluent_devices();
                let target = if hit == UiHit::SidebarDriveCard {
                    let drive_letter = self
                        .destination
                        .chars()
                        .next()
                        .filter(|c| c.is_ascii_alphabetic())
                        .map(|c| c.to_ascii_uppercase());
                    drive_letter.or_else(|| {
                        self.drives_cache
                            .iter()
                            .find(|d| d.ready)
                            .map(|d| d.letter.to_ascii_uppercase())
                    })
                } else {
                    let index = match hit {
                        UiHit::SidebarDeviceIdx(i) => i,
                        UiHit::SidebarDeviceT7 => 1,
                        _ => 0,
                    };
                    devices
                        .get(index.min(devices.len().saturating_sub(1)))
                        .and_then(|device| device.title.chars().next())
                        .filter(|letter| letter.is_ascii_alphabetic())
                        .map(|letter| letter.to_ascii_uppercase())
                };
                if let Some(letter) = target {
                    let label = self
                        .drives_cache
                        .iter()
                        .find(|d| d.letter.to_ascii_uppercase() == letter.to_ascii_uppercase())
                        .map(|d| {
                            if d.label.is_empty() {
                                format!("{}:", letter)
                            } else {
                                format!("{}: ({})", letter, d.label)
                            }
                        })
                        .unwrap_or_else(|| format!("{}:", letter));
                    self.open_local_browser(label, format!("{}:\\", letter), Some(letter));
                }
                return;
            }
            UiHit::SidebarAddMount => {
                self.open_add_mount_dialog();
                return;
            }
            UiHit::SidebarManageSites | UiHit::SidebarNavSites => {
                self.open_remote_sites_workspace();
                return;
            }
            UiHit::SidebarNavLan => {
                self.lan_peer_drop_page_open = false;
                self.navigate_to(TAB_LAN_TRANSFER);
                return;
            }
            UiHit::SidebarNavLanSub => {
                self.lan_peer_drop_page_open = true;
                self.navigate_to(TAB_LAN_TRANSFER);
                return;
            }
            UiHit::LanDropAddFiles => {
                let picked = dialogs::browse_for_files(self.hwnd);
                let mut added = Vec::new();
                for p in picked {
                    let pb = std::path::PathBuf::from(p);
                    if !self.lan_ws.queued_paths.contains(&pb) {
                        self.lan_ws.queued_paths.push(pb.clone());
                    }
                    added.push(pb);
                }
                if !added.is_empty() {
                    if let Some(h) = &self.wan_share_sender {
                        let _ = h.enqueue_batch(added);
                    }
                    self.lan_peer_drop_page_open = false;
                    self.update_workspace_edits_position();
                }
                self.invalidate();
                return;
            }
            UiHit::LanDropAddFolder => {
                let picked = dialogs::browse_for_folders(self.hwnd);
                let mut added = Vec::new();
                for p in picked {
                    let pb = std::path::PathBuf::from(p);
                    if !self.lan_ws.queued_paths.contains(&pb) {
                        self.lan_ws.queued_paths.push(pb.clone());
                    }
                    added.push(pb);
                }
                if !added.is_empty() {
                    if let Some(h) = &self.wan_share_sender {
                        let _ = h.enqueue_batch(added);
                    }
                    self.lan_peer_drop_page_open = false;
                    self.update_workspace_edits_position();
                }
                self.invalidate();
                return;
            }
            UiHit::LanDropDisconnect => {
                if let Some(h) = self.wan_share_sender.take() {
                    h.stop();
                }
                self.lan_ws.p2p_live = false;
                self.lan_peer_drop_page_open = false;
                self.lan_ws.reset_stopped(
                    crate::ui::i18n::t("share.status.stopped").to_string(),
                );
                self.update_workspace_edits_position();
                self.invalidate();
                return;
            }
            UiHit::LanRefreshNetwork => {
                if let Some(service) = &self.lan_ws.service {
                    service.refresh_network();
                }
                self.lan_ws.transfer_status_text =
                    crate::ui::i18n::t("lan.refresh_ip").to_string();
                self.invalidate();
                return;
            }
            UiHit::LanFixFirewall => {
                self.lan_ws.firewall.detail =
                    crate::ui::i18n::tf("lan.firewall.waiting_uac").to_string();
                let hwnd_raw = self.hwnd.0 as isize;
                // Authorize the LAN listener port and the fixed share-code port in one UAC prompt.
                let mut ports: Vec<u16> = Vec::new();
                for port in [self.lan_ws.active_port, self.settings.lan_share_code_port] {
                    if !ports.contains(&port) {
                        ports.push(port);
                    }
                }
                let _ = std::thread::spawn(move || {
                    let owner = HWND(hwnd_raw as *mut core::ffi::c_void);
                    let outcome = crate::net_transfer::firewall::request_elevated_firewall_rule_fix_blocking_for_ports(owner, &ports);
                    if outcome == crate::net_transfer::firewall::ElevationOutcome::Applied {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    let detail_code = match outcome {
                        crate::net_transfer::firewall::ElevationOutcome::Failed(code) => {
                            code as isize
                        }
                        _ => 0,
                    };
                    unsafe {
                        let _ = PostMessageW(
                            owner,
                            WM_APP + 61,
                            WPARAM(outcome.code()),
                            LPARAM(detail_code),
                        );
                    }
                });
                self.invalidate();
                return;
            }
            UiHit::LanTabSend => {
                self.lan_ws.active_right_tab = crate::ui::renderer::LanRightTab::Send;
                self.invalidate();
                return;
            }
            UiHit::LanTabReceive => {
                self.lan_ws.active_right_tab = crate::ui::renderer::LanRightTab::Receive;
                self.invalidate();
                return;
            }
            UiHit::LanDestPath => {
                return;
            }
            UiHit::LanAddFiles | UiHit::LanDropZone => {
                if self.lan_ws.transfer_active {
                    return;
                }
                let picked = dialogs::browse_for_files(self.hwnd);
                for p in picked {
                    let pb = std::path::PathBuf::from(p);
                    if !self.lan_ws.queued_paths.contains(&pb) {
                        self.lan_ws.queued_paths.push(pb);
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::LanAddFolder => {
                if self.lan_ws.transfer_active {
                    return;
                }
                let picked = dialogs::browse_for_folders(self.hwnd);
                for p in picked {
                    let pb = std::path::PathBuf::from(p);
                    if !self.lan_ws.queued_paths.contains(&pb) {
                        self.lan_ws.queued_paths.push(pb);
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::LanClearFiles => {
                if self.lan_ws.transfer_active || self.lan_ws.queued_paths.is_empty() {
                    return;
                }
                self.lan_ws.queued_paths.clear();
                self.lan_ws.queued_excluded.clear();
                self.invalidate();
                return;
            }
            UiHit::LanQueuedToggle(idx) => {
                if let Some(p) = self.lan_ws.queued_paths.get(idx).cloned() {
                    if !self.lan_ws.queued_excluded.insert(p.clone()) {
                        self.lan_ws.queued_excluded.remove(&p);
                    }
                    self.invalidate();
                }
                return;
            }
            UiHit::LanQueuedRemove(idx) => {
                if idx < self.lan_ws.queued_paths.len() {
                    let removed = self.lan_ws.queued_paths.remove(idx);
                    self.lan_ws.queued_excluded.remove(&removed);
                    self.invalidate();
                }
                return;
            }
            UiHit::HistoryRow(idx) => {
                if idx < self.history_rows.len() {
                    self.selected_history_row = idx as i32;
                    self.invalidate();
                }
                return;
            }
            UiHit::HistoryOpenExplorer(idx) => {
                if idx < self.history_rows.len() {
                    self.selected_history_row = idx as i32;
                    self.open_history_row_in_explorer(idx);
                    self.invalidate();
                }
                return;
            }
            UiHit::LanSelectPeer(idx) => {
                if idx < self.lan_ws.peers.len() {
                    self.lan_ws.selected_peer = idx as i32;
                    let addr = std::net::SocketAddrV4::new(
                        self.lan_ws.peers[idx].ip,
                        self.lan_ws.peers[idx].tcp_port,
                    );
                    if !self.lan_ws.checked_peers.insert(addr) {
                        self.lan_ws.checked_peers.remove(&addr);
                    }
                    Self::set_child_edit_text(self.lan_ws.manual_ip_edit, "");
                    self.invalidate();
                }
                return;
            }
            UiHit::LanSend => {
                if self.lan_ws.transfer_active || self.lan_ws.queued_paths.is_empty() {
                    return;
                }
                self.start_lan_send();
                return;
            }
            UiHit::LanShareCode => {
                self.start_wan_share_code_modal();
                return;
            }
            UiHit::LanEnterCode | UiHit::EmptyShareCode => {
                // While a persistent receive session runs this button is "Stop receiving".
                if self.lan_ws.share_recv_active {
                    if let Some(cancel) = self.wan_share_recv_cancel.take() {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    self.lan_ws.share_recv_active = false;
                    self.lan_ws.reset_stopped(
                        crate::ui::i18n::t("share.status.stopped").to_string(),
                    );
                    self.invalidate();
                    return;
                }
                self.modal_input_text.clear();
                self.modal_input_error.clear();
                self.try_sniff_clipboard_share_code(false);
                self.open_fluent_modal(crate::ui::renderer::FluentModalKind::ShareCodeEnter);
                return;
            }
            UiHit::LanOpenDest => {
                let dir = self.lan_ws.receive_dir.clone();
                let _ = std::fs::create_dir_all(&dir);
                let _ = crate::platform::shell::reveal_in_explorer(
                    self.hwnd,
                    &dir.to_string_lossy(),
                );
                return;
            }
            UiHit::LanPickDest => {
                if let Some(folder) = dialogs::browse_for_folder(self.hwnd) {
                    let pb = std::path::PathBuf::from(folder);
                    self.lan_ws.receive_dir = pb.clone();
                    if let Some(ref svc) = self.lan_ws.service {
                        svc.set_receive_dir(pb);
                    }
                    self.invalidate();
                }
                return;
            }
            UiHit::LanToggleMode => {
                if !self.lan_ws.transfer_active {
                    self.settings.lan_transport_mode = match self.settings.lan_transport_mode.as_str() {
                        "auto" => "udp".to_owned(),
                        "udp" => "tcp".to_owned(),
                        _ => "auto".to_owned(),
                    };
                    let _ = self.settings.save();
                    if let Some(ref svc) = self.lan_ws.service {
                        svc.update_config(
                            crate::net_transfer::udp_transport::LanTransferConfig::from_settings(
                                &self.settings,
                            ),
                        );
                    }
                    self.invalidate();
                }
                return;
            }
            UiHit::LanOfferAccept | UiHit::LanOfferDecline | UiHit::LanOfferTrust => {
                use crate::net_transfer::engine::OfferDecision;
                if let Some(offer) = self.lan_ws.incoming_offer.take() {
                    let dec = match hit {
                        UiHit::LanOfferAccept => OfferDecision::Accept,
                        UiHit::LanOfferTrust => OfferDecision::AcceptAndTrust,
                        _ => OfferDecision::Decline,
                    };
                    if let Some(ref svc) = self.lan_ws.service {
                        svc.respond_to_offer(offer.session_token, dec);
                    }
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteSelect(idx) => {
                self.select_workspace_site(idx);
                return;
            }
            UiHit::SiteTab(tab) => {
                self.sync_draft_from_site_edits();
                self.site_ws.active_tab = tab.min(2);
                self.update_workspace_edits_position();
                self.invalidate();
                return;
            }
            UiHit::SiteProtoNext => {
                use crate::ui::remote_protocol_ui::{
                    default_port_for, index_to_protocol, is_default_or_empty_port, protocol_label,
                    protocol_to_index, ALL_PROTOCOLS,
                };
                self.sync_draft_from_site_edits();
                let cur_idx = protocol_to_index(&self.site_ws.draft.protocol);
                let labels: Vec<&str> = ALL_PROTOCOLS.iter().map(|p| protocol_label(p)).collect();
                let picked = self
                    .pick_popup_option(self.layout.site_proto_btn, &labels, cur_idx)
                    .unwrap_or((cur_idx + 1) % ALL_PROTOCOLS.len());
                let new_proto = index_to_protocol(picked);
                self.site_ws.draft.protocol = new_proto.to_string();
                let cur_port = Self::get_child_edit_text(self.site_ws.port_edit);
                if !self.site_ws.port_manually_edited || is_default_or_empty_port(&cur_port) {
                    let dp = default_port_for(new_proto);
                    let port_txt = if dp == 0 {
                        String::new()
                    } else {
                        dp.to_string()
                    };
                    self.set_site_port_auto(&port_txt);
                    self.site_ws.port_manually_edited = false;
                    self.site_ws.draft.port = dp;
                }
                if new_proto == "unc" {
                    self.start_remote_smb_scan();
                }
                self.update_workspace_edits_position();
                self.invalidate();
                return;
            }
            UiHit::SiteSmbRescan => {
                self.start_remote_smb_scan();
                return;
            }
            UiHit::SiteSmbSelect(idx) => {
                if let Some(host) = self.site_ws.smb_hosts.get(idx).cloned() {
                    let target_host = if !host.name.is_empty() && host.name != host.address {
                        host.name.clone()
                    } else {
                        host.address.clone()
                    };
                    let mut unc_path = format!(r"\\{}\", target_host);
                    // Enumerate public disk shares on the selected host (hiding IPC$/ADMIN$/C$).
                    let shares = crate::platform::smb_discovery::enumerate_smb_shares(&target_host);
                    if shares.len() == 1 {
                        unc_path = format!(r"\\{}\{}", target_host, shares[0]);
                    } else if shares.len() > 1 {
                        let items: Vec<String> = shares
                            .iter()
                            .map(|s| format!(r"\\{}\{}", target_host, s))
                            .collect();
                        let spec = crate::ui::fluent_dialog::FluentFormSpec::new(
                            crate::ui::i18n::t("smb.picker.title"),
                        )
                        .width_dip(480)
                        .field(crate::ui::fluent_dialog::FluentField::list(
                            "share",
                            &format!("{} ({})", crate::ui::i18n::t("smb.picker.subtitle"), target_host),
                            items,
                            Some(0),
                            180,
                        ))
                        .button(crate::ui::i18n::t("settings.btn.cancel"), false)
                        .button(crate::ui::i18n::t("settings.btn.ok"), true);
                        if let Some(res) = crate::ui::fluent_dialog::show_fluent_form(
                            self.hwnd,
                            &spec,
                            self.is_dark(),
                            self.dpi,
                        ) {
                            if res.button_index == 1 {
                                if let Some(s_idx) = res.index("share") {
                                    if let Some(share) = shares.get(s_idx) {
                                        unc_path = format!(r"\\{}\{}", target_host, share);
                                    }
                                }
                            }
                        }
                    }
                    self.site_ws.draft.remote_path = unc_path.clone();
                    Self::set_child_edit_text(self.site_ws.path_edit, &unc_path);
                    let cur_name = Self::get_child_edit_text(self.site_ws.name_edit);
                    if cur_name.trim().is_empty() || cur_name.trim() == "New Connection" {
                        self.site_ws.draft.name = target_host;
                        Self::set_child_edit_text(self.site_ws.name_edit, &self.site_ws.draft.name);
                    }
                    self.invalidate();
                }
                return;
            }
            UiHit::SitePassiveToggle => {
                self.site_ws.draft.passive = !self.site_ws.draft.passive;
                self.invalidate();
                return;
            }
            UiHit::SiteUntrustedToggle => {
                self.site_ws.draft.accept_untrusted_certs =
                    !self.site_ws.draft.accept_untrusted_certs;
                self.invalidate();
                return;
            }
            UiHit::SiteAnonToggle => {
                self.site_ws.anonymous = !self.site_ws.anonymous;
                if self.site_ws.anonymous {
                    Self::set_child_edit_text(self.site_ws.user_edit, "anonymous");
                    Self::set_child_edit_text(self.site_ws.pass_edit, "guest@supercopy.org");
                }
                self.invalidate();
                return;
            }
            UiHit::SiteUncAuthToggle => {
                self.site_ws.unc_custom_auth = !self.site_ws.unc_custom_auth;
                if !self.site_ws.unc_custom_auth {
                    Self::set_child_edit_text(self.site_ws.user_edit, "");
                    Self::set_child_edit_text(self.site_ws.pass_edit, "");
                }
                self.update_edit_position();
                self.invalidate();
                return;
            }
            UiHit::SiteKeepaliveToggle => {
                self.site_ws.draft.keepalive_enabled = !self.site_ws.draft.keepalive_enabled;
                self.invalidate();
                return;
            }
            UiHit::SiteReuseTlsToggle => {
                self.site_ws.draft.reuse_tls_session = !self.site_ws.draft.reuse_tls_session;
                self.invalidate();
                return;
            }
            UiHit::SiteCacheDirToggle => {
                self.site_ws.draft.cache_directory = !self.site_ws.draft.cache_directory;
                self.invalidate();
                return;
            }
            UiHit::SiteKnownHostsToggle => {
                self.site_ws.draft.use_user_known_hosts = !self.site_ws.draft.use_user_known_hosts;
                self.invalidate();
                return;
            }
            UiHit::SitePassEye => {
                self.site_ws.show_password = !self.site_ws.show_password;
                if !self.site_ws.pass_edit.is_invalid() {
                    let ch = if self.site_ws.show_password { 0 } else { 0x25CF };
                    unsafe {
                        let _ = SendMessageW(
                            self.site_ws.pass_edit,
                            EM_SETPASSWORDCHAR_MSG,
                            WPARAM(ch),
                            LPARAM(0),
                        );
                        let _ = InvalidateRect(self.site_ws.pass_edit, None, true);
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::SiteNew => {
                self.new_workspace_site();
                return;
            }
            UiHit::SiteDelete => {
                self.delete_workspace_site();
                return;
            }
            UiHit::SiteSave => {
                let _ = self.save_workspace_site();
                return;
            }
            UiHit::SiteTest => {
                self.test_workspace_site();
                return;
            }
            UiHit::SiteMount => {
                self.mount_workspace_site();
                return;
            }
            UiHit::SiteIpVerNext => {
                let opts = [
                    crate::ui::i18n::tf("ftp.adv.ip_ver.auto"),
                    crate::ui::i18n::tf("ftp.adv.ip_ver.v4"),
                    crate::ui::i18n::tf("ftp.adv.ip_ver.v6"),
                ];
                let cur = (self.site_ws.draft.ip_version as usize).min(2);
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_ip_ver, &opts, cur) {
                    self.site_ws.draft.ip_version = sel as u8;
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteMinTlsNext => {
                let opts = [
                    crate::ui::i18n::tf("ftp.adv.tls10_compat"),
                    "TLS 1.1",
                    crate::ui::i18n::tf("ftp.adv.tls12_default"),
                    crate::ui::i18n::tf("ftp.adv.tls13_max"),
                ];
                let cur = (self.site_ws.draft.min_tls_version as usize).min(3);
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_min_tls, &opts, cur)
                {
                    self.site_ws.draft.min_tls_version = sel as u8;
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteMaxTlsNext => {
                let opts = ["TLS 1.2", crate::ui::i18n::tf("ftp.adv.tls13_default")];
                let cur = (self.site_ws.draft.max_tls_version as usize).min(1);
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_max_tls, &opts, cur)
                {
                    self.site_ws.draft.max_tls_version = sel as u8;
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteHostKeyNext => {
                use crate::ui::i18n::t;
                let opts = [
                    t("ftp.adv.hostkey.ask"),
                    t("ftp.adv.hostkey.accept_new"),
                    t("ftp.adv.hostkey.strict"),
                ];
                let cur = (self.site_ws.draft.host_key_policy as usize).min(2);
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_host_key, &opts, cur)
                {
                    self.site_ws.draft.host_key_policy = sel as u8;
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteCharsetNext => {
                let opts = [
                    crate::ui::i18n::tf("ftp.adv.charset.auto"),
                    crate::ui::i18n::tf("ftp.adv.charset.utf8"),
                    crate::ui::i18n::tf("ftp.adv.charset.ansi"),
                    "ISO-8859-1 (Latin-1)",
                    crate::ui::i18n::tf("ftp.adv.charset.cjk"),
                ];
                let cur = match self.site_ws.draft.charset_encoding.to_uppercase().as_str() {
                    "AUTO" => 0,
                    "ANSI" => 2,
                    "ISO-8859-1" => 3,
                    "GBK" | "BIG5" => 4,
                    _ => 1,
                };
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_charset, &opts, cur)
                {
                    self.site_ws.draft.charset_encoding = match sel {
                        0 => "Auto",
                        2 => "ANSI",
                        3 => "ISO-8859-1",
                        4 => "GBK",
                        _ => "UTF-8",
                    }
                    .to_string();
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteXferModeNext => {
                let opts = [
                    crate::ui::i18n::tf("ftp.adv.xfer.binary"),
                    crate::ui::i18n::tf("ftp.adv.xfer.ascii"),
                ];
                let cur = (self.site_ws.draft.transfer_mode as usize).min(1);
                if let Some(sel) =
                    self.pick_popup_option(self.layout.site_btn_xfer_mode, &opts, cur)
                {
                    self.site_ws.draft.transfer_mode = sel as u8;
                    self.invalidate();
                }
                return;
            }
            UiHit::SiteBufferNext => {
                let opts = [
                    crate::ui::i18n::tf("ftp.adv.buf.64k"),
                    "256 KB",
                    crate::ui::i18n::tf("ftp.adv.buf.1m"),
                    crate::ui::i18n::tf("ftp.adv.buf.4m"),
                    crate::ui::i18n::tf("ftp.adv.buf.16m"),
                ];
                let cur = match self.site_ws.draft.buffer_size_kb {
                    64 => 0,
                    256 => 1,
                    4096 => 3,
                    16384 => 4,
                    _ => 2,
                };
                if let Some(sel) = self.pick_popup_option(self.layout.site_btn_buffer, &opts, cur) {
                    self.site_ws.draft.buffer_size_kb = match sel {
                        0 => 64,
                        1 => 256,
                        3 => 4096,
                        4 => 16384,
                        _ => 1024,
                    };
                    self.invalidate();
                }
                return;
            }
            UiHit::SidebarMount(i) => {
                self.open_mount_browser(i);
                return;
            }
            UiHit::SidebarMountAction(i) => {
                self.toggle_mount_connection(i);
                return;
            }
            UiHit::FooterMiniPause => {
                if self.running {
                    if self.paused {
                        self.resume_operation();
                    } else {
                        self.pause_operation();
                    }
                }
                return;
            }
            UiHit::FooterSpeedLimit => {
                let cur_mb = (self.settings.speed_limit_bytes_per_sec / (1024 * 1024)) as u32;
                self.modal_speed_mb = cur_mb;
                self.modal_input_text = if cur_mb == 0 { String::new() } else { cur_mb.to_string() };
                self.open_fluent_modal(crate::ui::renderer::FluentModalKind::SpeedLimit);
                return;
            }
            UiHit::BrowserToggleHidden => {
                self.toggle_show_hidden_files();
                return;
            }
            UiHit::BrowserDualToggle => {
                self.toggle_browser_dual_pane();
                return;
            }
            UiHit::BrowserDualCopy => {
                self.browser_dual_transfer(false);
                return;
            }
            UiHit::BrowserDualMove => {
                self.browser_dual_transfer(true);
                return;
            }
            UiHit::BrowserDualSwap => {
                if self.browser_dual_pane {
                    self.browser_panes.swap(0, 1);
                    self.browser_active_pane = 1 - self.active_browser_pane();
                    self.invalidate();
                }
                return;
            }
            UiHit::BrowserPaneDrivePicker(p) => {
                self.open_pane_drive_picker(p);
                return;
            }
            UiHit::BrowserPaneUp(p) => {
                self.browser_active_pane = p.min(1);
                self.browser_go_up_for_pane(p);
                return;
            }
            UiHit::BrowserPaneRefresh(p) => {
                self.browser_active_pane = p.min(1);
                self.browser_refresh_pane(p);
                return;
            }
            UiHit::BrowserDestChange => {
                let _ = self.browse_destination();
                return;
            }
            UiHit::BrowserDestClear => {
                self.set_destination("");
                self.invalidate();
                return;
            }
            UiHit::BrowserPaneActivate(p) => {
                self.browser_active_pane = p.min(1);
                self.invalidate();
                return;
            }
            UiHit::BrowserCrumb(p, seg_idx) => {
                let pm = self.build_browser_pane_model(p);
                self.browser_active_pane = p.min(1);
                if let Some((_, target_path)) = pm.crumbs.get(seg_idx) {
                    let next = target_path.clone();
                    let pa = p.min(1);
                    if !next.is_empty() && next != self.browser_panes[pa].path {
                        self.browser_panes[pa].path = next;
                        self.start_browser_listing_for_pane(pa);
                    } else if seg_idx + 1 == pm.crumbs.len() {
                        // Clicking the active/current folder segment enters inline path edit mode.
                        self.begin_browser_path_edit(pa);
                        return;
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::BrowserCrumbsEmpty(p) | UiHit::BrowserEditPath(p) => {
                self.begin_browser_path_edit(p);
                return;
            }
            UiHit::BrowserFilterClear(p) => {
                self.close_browser_filter(p);
                return;
            }
            UiHit::BrowserUp => {
                let p = self.active_browser_pane();
                self.browser_go_up_for_pane(p);
                return;
            }
            UiHit::BrowserRefresh => {
                let p = self.active_browser_pane();
                self.browser_refresh_pane(p);
                return;
            }
            UiHit::BrowserAddTransfer => {
                let p = self.active_browser_pane();
                self.browser_add_to_transfer_from_pane(p);
                return;
            }
            UiHit::BrowserSetDest => {
                let p = self.active_browser_pane();
                self.browser_set_as_destination_from_pane(p);
                return;
            }
            UiHit::BrowserPaneSelectAll(p) => {
                let pa = p.min(1);
                self.browser_active_pane = pa;
                let st = &mut self.browser_panes[pa];
                let all_selected = !st.entries.is_empty() && st.selected_set.len() >= st.entries.len();
                let len = st.entries.len();
                let set = Arc::make_mut(&mut st.selected_set);
                set.clear();
                if !all_selected {
                    for idx in 0..len {
                        set.insert(idx);
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::BrowserSelectAll => {
                let pa = self.active_browser_pane();
                let st = &mut self.browser_panes[pa];
                let all_selected = !st.entries.is_empty() && st.selected_set.len() >= st.entries.len();
                let len = st.entries.len();
                let set = Arc::make_mut(&mut st.selected_set);
                set.clear();
                if !all_selected {
                    for idx in 0..len {
                        set.insert(idx);
                    }
                }
                self.invalidate();
                return;
            }
            UiHit::BrowserPaneSort(p, col) => {
                self.toggle_browser_sort_for_pane(p, col);
                return;
            }
            UiHit::BrowserSortName => {
                let p = self.active_browser_pane();
                self.toggle_browser_sort_for_pane(p, 0);
                return;
            }
            UiHit::BrowserSortSize => {
                let p = self.active_browser_pane();
                self.toggle_browser_sort_for_pane(p, 1);
                return;
            }
            UiHit::BrowserSortModified => {
                let p = self.active_browser_pane();
                self.toggle_browser_sort_for_pane(p, 2);
                return;
            }
            UiHit::BrowserPaneRowCheck(p, i) => {
                let pa = p.min(1);
                self.browser_active_pane = pa;
                let st = &mut self.browser_panes[pa];
                let set = Arc::make_mut(&mut st.selected_set);
                if !set.remove(&i) {
                    set.insert(i);
                }
                st.selected = i as i32;
                st.anchor = Some(i);
                self.focused = UiHit::BrowserPaneRow(pa, i);
                self.invalidate();
                return;
            }
            UiHit::BrowserRowCheck(i) => {
                let pa = self.active_browser_pane();
                let st = &mut self.browser_panes[pa];
                let set = Arc::make_mut(&mut st.selected_set);
                if !set.remove(&i) {
                    set.insert(i);
                }
                st.selected = i as i32;
                st.anchor = Some(i);
                self.focused = UiHit::BrowserPaneRow(pa, i);
                self.invalidate();
                return;
            }
            UiHit::BrowserPaneRow(p, i) => {
                let pa = p.min(1);
                self.browser_active_pane = pa;
                if keyboard {
                    self.browser_activate_row_in_pane(pa, i);
                } else {
                    let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    let st = &mut self.browser_panes[pa];
                    if shift {
                        let anchor = st.anchor.unwrap_or(i);
                        let set = Arc::make_mut(&mut st.selected_set);
                        set.clear();
                        for idx in anchor.min(i)..=anchor.max(i) {
                            set.insert(idx);
                        }
                        st.selected = i as i32;
                    } else if control {
                        let set = Arc::make_mut(&mut st.selected_set);
                        if !set.remove(&i) {
                            set.insert(i);
                        }
                        st.selected = i as i32;
                        st.anchor = Some(i);
                    } else {
                        Arc::make_mut(&mut st.selected_set).clear();
                        st.selected = i as i32;
                        st.anchor = Some(i);
                    }
                    self.focused = UiHit::BrowserPaneRow(pa, i);
                    self.invalidate();
                }
                return;
            }
            UiHit::BrowserRow(i) => {
                let pa = self.active_browser_pane();
                if keyboard {
                    self.browser_activate_row_in_pane(pa, i);
                } else {
                    // SAFETY: GetKeyState has no preconditions.
                    let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    let st = &mut self.browser_panes[pa];
                    if shift {
                        let anchor = st.anchor.unwrap_or(i);
                        let set = Arc::make_mut(&mut st.selected_set);
                        set.clear();
                        for idx in anchor.min(i)..=anchor.max(i) {
                            set.insert(idx);
                        }
                        st.selected = i as i32;
                    } else if control {
                        let set = Arc::make_mut(&mut st.selected_set);
                        if !set.remove(&i) {
                            set.insert(i);
                        }
                        st.selected = i as i32;
                        st.anchor = Some(i);
                    } else {
                        Arc::make_mut(&mut st.selected_set).clear();
                        st.selected = i as i32;
                        st.anchor = Some(i);
                    }
                    self.focused = UiHit::BrowserPaneRow(pa, i);
                    self.invalidate();
                }
                return;
            }
            UiHit::ConsoleDrawerClose => {
                self.set_console_drawer_open(false);
                return;
            }
            UiHit::ConsoleDrawerClear => {
                crate::platform::console::clear_events();
                self.console_log_gen = u64::MAX;
                self.sync_console_drawer();
                self.invalidate();
                return;
            }
            UiHit::ConsoleDrawerCopy => {
                let joined = self.console_lines.join("\r\n");
                copy_text_to_clipboard(self.hwnd, &joined);
                return;
            }
            UiHit::ConsoleDrawerNative => {
                let _ = crate::platform::console::toggle_console();
                return;
            }
            UiHit::SearchBox => {
                // The frame's own margin forwards focus to the native text control.
                if !self.search_edit.is_invalid() {
                    // SAFETY: the EDIT is live.
                    unsafe {
                        let _ = SetFocus(self.search_edit);
                    }
                }
                self.focused = UiHit::SearchBox;
                self.focus_visible = true;
                if !self.search_query.trim().is_empty() {
                    self.refresh_search_hits();
                }
                self.invalidate();
                return;
            }
            UiHit::SearchResult(i) => {
                self.execute_search_hit(i);
                return;
            }
            UiHit::NewTransfer => {
                // "New transfer" opens the composer page: source, destination, list, the options
                // rail and the Copy/Move actions all live there (the dashboard is the progress view).
                self.show_embedded_settings(false);
                self.fluent_sidebar_tab = TAB_TRANSFERS;
                self.set_composer_open(true);
                return;
            }
            _ => {}
        }
        // Queue rows: remove exactly the row that was drawn, never a fixed index.
        let queue_index = match hit {
            UiHit::QueueCancel0 => Some(0usize),
            UiHit::QueueCancel1 => Some(1usize),
            UiHit::QueueCancel2 => Some(2usize),
            _ => None,
        };
        if let Some(row_index) = queue_index {
            let skip = usize::from(self.running && !self.entries.is_empty());
            let entry_queue_len = self.entries.len().saturating_sub(skip);
            let absolute = self.queue_scroll + row_index;
            if absolute >= entry_queue_len {
                // Cancel a queued waiting batch (`PendingTransferBatch`) even while a transfer is running.
                let batch_idx = absolute - entry_queue_len;
                if batch_idx < self.pending_batches.len() {
                    if let Some(removed) = self.pending_batches.remove(batch_idx) {
                        crate::platform::console::log_event(
                            "QUEUE",
                            &format!("Removed waiting batch #{} from queue.", removed.id),
                        );
                    }
                    let total_q = self.fluent_queue_rows().len();
                    let vis = self.layout.queue_rows_visible.max(1) as usize;
                    self.queue_scroll = self.queue_scroll.min(total_q.saturating_sub(vis));
                    self.invalidate();
                }
                return;
            }
            let entry_abs = skip + absolute;
            if self.running || entry_abs >= self.entries.len() {
                return;
            }
            self.select_row(entry_abs as i32, false, false);
            self.remove_selected();
            let total_q = self.fluent_queue_rows().len();
            let vis = self.layout.queue_rows_visible.max(1) as usize;
            self.queue_scroll = self.queue_scroll.min(total_q.saturating_sub(vis));
            self.invalidate();
            return;
        }
        if self.running {
            match hit {
                UiHit::Pause | UiHit::ActivePause => {
                    if self.paused {
                        self.resume_operation();
                    } else {
                        self.pause_operation();
                    }
                }
                UiHit::Resume => self.resume_operation(),
                UiHit::Cancel | UiHit::ActiveCancel => self.cancel_operation(),
                UiHit::ActiveGraphToggle => {
                    self.active_graph_expanded = !self.active_graph_expanded;
                    self.compute_layout_internal();
                    self.invalidate();
                }
                // Composer remains interactive while running using the isolated `composer_draft_*` state.
                UiHit::AddFiles | UiHit::EmptyAddFiles if self.composer_open => {
                    self.add_files_dialog();
                }
                UiHit::AddFolder | UiHit::EmptyAddFolder if self.composer_open => {
                    self.add_folder_dialog();
                }
                UiHit::Remove if self.composer_open => self.remove_selected(),
                UiHit::Clear if self.composer_open => self.clear_entries(),
                UiHit::Browse if self.composer_open => {
                    self.browse_destination();
                }
                UiHit::DestinationField if self.composer_open => {
                    if !self.edit.is_invalid() {
                        unsafe {
                            let _ = SetFocus(self.edit);
                        }
                    }
                }
                UiHit::RailModeCopy if self.composer_open => {
                    if !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        self.set_transfer_kind(JobKind::Copy);
                    }
                }
                UiHit::RailModeMove if self.composer_open => {
                    if !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        self.set_transfer_kind(JobKind::Move);
                    }
                }
                UiHit::RailPolicyOverwrite if self.composer_open => {
                    if !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        self.policy_index = 0;
                        self.options.conflict = ConflictPolicy::Overwrite;
                        if self.transfer_mode == crate::core::types::TransferMode::MoveNoOverwrite {
                            self.transfer_mode = crate::core::types::TransferMode::MoveOverwrite;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        } else if self.transfer_mode == crate::core::types::TransferMode::DiffNoOverwrite {
                            self.transfer_mode = crate::core::types::TransferMode::DiffSizeDate;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        }
                        self.invalidate();
                    }
                }
                UiHit::RailPolicySkip if self.composer_open => {
                    if !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        self.policy_index = 1;
                        self.options.conflict = ConflictPolicy::Skip;
                        if self.transfer_mode == crate::core::types::TransferMode::MoveOverwrite {
                            self.transfer_mode = crate::core::types::TransferMode::MoveNoOverwrite;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        } else if self.transfer_mode == crate::core::types::TransferMode::CopyOverwrite
                            || self.transfer_mode == crate::core::types::TransferMode::DiffSizeDate
                        {
                            self.transfer_mode = crate::core::types::TransferMode::DiffNoOverwrite;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        }
                        self.invalidate();
                    }
                }
                UiHit::RailPolicyRename if self.composer_open => {
                    if !self.transfer_mode.is_delete()
                        && !self.transfer_mode.is_verify()
                        && !self.transfer_mode.is_sync()
                    {
                        self.policy_index = 2;
                        self.options.conflict = ConflictPolicy::Rename;
                        if self.transfer_mode == crate::core::types::TransferMode::MoveNoOverwrite {
                            self.transfer_mode = crate::core::types::TransferMode::MoveOverwrite;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        } else if self.transfer_mode == crate::core::types::TransferMode::DiffNoOverwrite {
                            self.transfer_mode = crate::core::types::TransferMode::DiffSizeDate;
                            self.options.transfer_mode = self.transfer_mode;
                            self.sync_transfer_mode_menu();
                        }
                        self.invalidate();
                    }
                }
                UiHit::RailVerify if self.composer_open => {
                    if !self.transfer_mode.is_delete() && !self.transfer_mode.is_verify() {
                        self.options.verify = !self.options.verify;
                        self.invalidate();
                    }
                }
                UiHit::RailTimestamps if self.composer_open => {
                    self.options.preserve_timestamps = !self.options.preserve_timestamps;
                    self.invalidate();
                }
                UiHit::RailAttributes if self.composer_open => {
                    self.options.preserve_attributes = !self.options.preserve_attributes;
                    self.invalidate();
                }
                UiHit::RailAcl if self.composer_open => {
                    self.options.preserve_acl = !self.options.preserve_acl;
                    self.invalidate();
                }
                UiHit::SwapPaths if self.composer_open => {
                    self.read_edit_destination();
                    if let Some(first) = self.composer_draft_entries.first().map(|e| e.path.clone()) {
                        let old_dest = trim_copy(&self.composer_draft_destination);
                        self.composer_draft_destination = first;
                        self.composer_draft_entries.clear();
                        if !old_dest.is_empty() {
                            self.add_paths(&[old_dest]);
                        }
                        if !self.edit.is_invalid() {
                            let wide = to_wide(&self.composer_draft_destination);
                            unsafe {
                                let _ = SetWindowTextW(self.edit, PCWSTR::from_raw(wide.as_ptr()));
                            }
                        }
                        self.invalidate();
                    }
                }
                UiHit::Copy | UiHit::Move if self.composer_open => {
                    self.read_edit_destination();
                    let sources: Vec<String> = self
                        .composer_draft_entries
                        .iter()
                        .map(|e| e.path.clone())
                        .collect();
                    let dest = trim_copy(&self.composer_draft_destination);
                    let kind = if hit == UiHit::Move || self.mode_index == 1 {
                        JobKind::Move
                    } else {
                        JobKind::Copy
                    };
                    if !sources.is_empty()
                        && (!dest.is_empty()
                            || self.transfer_mode.is_delete()
                            || self.transfer_mode.is_verify())
                    {
                        let mode = self.transfer_mode;
                        self.composer_draft_entries.clear();
                        self.set_composer_open(false);
                        self.enqueue_transfer_batch(sources, dest, kind, mode);
                    }
                }
                _ => {}
            }
            return;
        }
        match hit {
            UiHit::ActiveGraphToggle => {
                self.active_graph_expanded = !self.active_graph_expanded;
                self.compute_layout_internal();
                self.invalidate();
            }
            UiHit::ActivePause => {
                if !self.entries.is_empty() && !matches!(self.current_job_status(), JobStatus::Failed { .. }) {
                    self.start_operation(self.current_kind);
                }
            }
            UiHit::ActiveCancel => {
                self.clear_entries();
            }
            UiHit::ActiveRetryFailed => self.retry_failed_items(),
            UiHit::ActiveErrorToggle => {
                self.active_error_expanded = !self.active_error_expanded;
                self.invalidate();
            }
            UiHit::AddFiles => self.add_files_dialog(),
            UiHit::AddFolder => self.add_folder_dialog(),
            UiHit::Remove => self.remove_selected(),
            UiHit::Clear => self.clear_entries(),
            UiHit::Browse => {
                self.browse_destination();
            }
            UiHit::SwapPaths => {
                self.swap_source_destination();
            }
            UiHit::Copy => {
                let kind = if self.mode_index == 1 {
                    JobKind::Move
                } else {
                    JobKind::Copy
                };
                if !self.transfer_mode.is_delete()
                    && !self.transfer_mode.is_verify()
                    && !self.transfer_mode.is_sync()
                {
                    self.set_transfer_kind(kind);
                }
                self.start_operation(kind);
            }
            UiHit::Move => {
                if !self.transfer_mode.is_delete()
                    && !self.transfer_mode.is_verify()
                    && !self.transfer_mode.is_sync()
                {
                    self.set_transfer_kind(JobKind::Move);
                }
                self.start_operation(JobKind::Move);
            }
            UiHit::RailModeCopy => {
                if self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || self.transfer_mode.is_sync()
                {
                    return;
                }
                self.focused = UiHit::RailModeCopy;
                self.set_transfer_kind(JobKind::Copy);
            }
            UiHit::RailModeMove => {
                if self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || self.transfer_mode.is_sync()
                {
                    return;
                }
                self.focused = UiHit::RailModeMove;
                self.set_transfer_kind(JobKind::Move);
            }
            UiHit::RailPolicyOverwrite => {
                if self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || self.transfer_mode.is_sync()
                {
                    return;
                }
                self.policy_index = 0;
                self.options.conflict = ConflictPolicy::Overwrite;
                self.settings.default_conflict_policy = ConflictPolicy::Overwrite;
                if self.transfer_mode == crate::core::types::TransferMode::MoveNoOverwrite {
                    self.transfer_mode = crate::core::types::TransferMode::MoveOverwrite;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                } else if self.transfer_mode == crate::core::types::TransferMode::DiffNoOverwrite {
                    self.transfer_mode = crate::core::types::TransferMode::DiffSizeDate;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                }
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailPolicyOverwrite;
                self.invalidate();
            }
            UiHit::RailPolicySkip => {
                if self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || self.transfer_mode.is_sync()
                {
                    return;
                }
                self.policy_index = 1;
                self.options.conflict = ConflictPolicy::Skip;
                self.settings.default_conflict_policy = ConflictPolicy::Skip;
                if self.transfer_mode == crate::core::types::TransferMode::MoveOverwrite {
                    self.transfer_mode = crate::core::types::TransferMode::MoveNoOverwrite;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                } else if self.transfer_mode == crate::core::types::TransferMode::CopyOverwrite
                    || self.transfer_mode == crate::core::types::TransferMode::DiffSizeDate
                {
                    self.transfer_mode = crate::core::types::TransferMode::DiffNoOverwrite;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                }
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailPolicySkip;
                self.invalidate();
            }
            UiHit::RailPolicyRename => {
                if self.transfer_mode.is_delete()
                    || self.transfer_mode.is_verify()
                    || self.transfer_mode.is_sync()
                {
                    return;
                }
                self.policy_index = 2;
                self.options.conflict = ConflictPolicy::Rename;
                self.settings.default_conflict_policy = ConflictPolicy::Rename;
                if self.transfer_mode == crate::core::types::TransferMode::MoveNoOverwrite {
                    self.transfer_mode = crate::core::types::TransferMode::MoveOverwrite;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                } else if self.transfer_mode == crate::core::types::TransferMode::DiffNoOverwrite {
                    self.transfer_mode = crate::core::types::TransferMode::DiffSizeDate;
                    self.options.transfer_mode = self.transfer_mode;
                    self.sync_transfer_mode_menu();
                }
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailPolicyRename;
                self.invalidate();
            }
            UiHit::RailVerify => {
                if self.transfer_mode.is_delete() || self.transfer_mode.is_verify() {
                    return;
                }
                self.options.verify = !self.options.verify;
                self.settings.verify_by_default = self.options.verify;
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailVerify;
                self.invalidate();
            }
            UiHit::RailTimestamps => {
                if self.transfer_mode.is_delete() || self.transfer_mode.is_verify() {
                    return;
                }
                self.options.preserve_timestamps = !self.options.preserve_timestamps;
                self.settings.preserve_timestamps = self.options.preserve_timestamps;
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailTimestamps;
                self.invalidate();
            }
            UiHit::RailAttributes => {
                if self.transfer_mode.is_delete() || self.transfer_mode.is_verify() {
                    return;
                }
                self.options.preserve_attributes = !self.options.preserve_attributes;
                self.settings.preserve_attributes = self.options.preserve_attributes;
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailAttributes;
                self.invalidate();
            }
            UiHit::RailAcl => {
                if self.transfer_mode.is_delete() || self.transfer_mode.is_verify() {
                    return;
                }
                if !self.options.preserve_acl && !self.is_pro() {
                    if !self.show_pro_feature_prompt("Preserving NTFS Security ACLs") {
                        return;
                    }
                }
                self.options.preserve_acl = !self.options.preserve_acl;
                self.settings.preserve_acl = self.options.preserve_acl;
                if !self.self_test_mode {
                    let _ = self.settings.save();
                }
                self.focused = UiHit::RailAcl;
                self.invalidate();
            }
            UiHit::RailWorkersMinus => {
                self.focused = UiHit::RailWorkersMinus;
                self.set_workers(self.worker_setting - 1);
            }
            UiHit::RailWorkersPlus => {
                self.focused = UiHit::RailWorkersPlus;
                self.set_workers(self.worker_setting + 1);
            }
            UiHit::SourceField => {
                self.focused = UiHit::SourceField;
                self.invalidate();
                if !self.running {
                    let shift = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    if shift {
                        self.add_folder_dialog();
                    } else {
                        self.add_files_dialog();
                    }
                }
            }
            UiHit::DestinationField => {
                self.focused = UiHit::DestinationField;
                // SAFETY: the EDIT is live.
                unsafe {
                    let _ = SetFocus(self.edit);
                }
                self.invalidate();
            }
            UiHit::EmptyAddFiles => {
                let was_empty = self.entries.is_empty();
                self.add_files_dialog();
                if was_empty
                    && !self.running
                    && !self.entries.is_empty()
                    && self.fluent_sidebar_tab == TAB_TRANSFERS
                    && !self.composer_open
                {
                    self.set_composer_open(true);
                }
            }
            UiHit::EmptyAddFolder => {
                let was_empty = self.entries.is_empty();
                self.add_folder_dialog();
                if was_empty
                    && !self.running
                    && !self.entries.is_empty()
                    && self.fluent_sidebar_tab == TAB_TRANSFERS
                    && !self.composer_open
                {
                    self.set_composer_open(true);
                }
            }
            UiHit::EmptyAddRemote => {
                let was_empty = self.entries.is_empty();
                self.open_ftp_dialog(false);
                if was_empty
                    && !self.running
                    && !self.entries.is_empty()
                    && self.fluent_sidebar_tab == TAB_TRANSFERS
                    && !self.composer_open
                {
                    self.set_composer_open(true);
                }
            }
            _ => {}
        }
    }

    fn move_list_focus(&mut self, row: i32, extend: bool) {
        if row < 0 || row >= self.entries.len() as i32 {
            return;
        }
        self.focused = UiHit::List;
        self.focused_row = row;
        self.focus_visible = true;
        self.select_row(row, false, extend);
        self.ensure_focused_row_visible();
        self.invalidate();
    }

    fn ensure_focused_row_visible(&mut self) {
        if self.focused_row < 0 {
            return;
        }
        let visible = self.layout.visible_rows.max(1);
        if self.focused_row < self.scroll_offset {
            self.scroll_offset = self.focused_row;
        } else if self.focused_row >= self.scroll_offset + visible {
            self.scroll_offset = self.focused_row - visible + 1;
        }
    }

    fn set_workers(&mut self, value: i32) {
        if self.running {
            return;
        }
        if value > 2 && !self.is_pro() {
            self.show_pro_feature_prompt("Multi-Threaded Transfer (>2 Workers)");
            return;
        }
        let clamped = value.clamp(0, theme::K_STEPPER_MAX as i32);
        if clamped == self.worker_setting {
            return;
        }
        self.worker_setting = clamped;
        self.options.workers = clamped;
        self.settings.workers = clamped;
        if !self.self_test_mode {
            let _ = self.settings.save();
        }
        self.invalidate();
    }

    // ---- Motion ------------------------------------------------------------------------------

    fn target_progress(&self) -> f32 {
        if self.progress.total_bytes > 0 {
            return (self.progress.completed_bytes as f64 / self.progress.total_bytes as f64)
                .clamp(0.0, 1.0) as f32;
        }
        if self.progress.total_files > 0 {
            return (self.progress.completed_files as f64 / self.progress.total_files as f64)
                .clamp(0.0, 1.0) as f32;
        }
        0.0
    }

    fn snap_progress(&mut self) {
        self.display_progress = self.target_progress();
        self.stop_motion();
    }

    fn start_motion(&mut self, duration_ms: i32) {
        if self.hwnd.is_invalid() || duration_ms <= 0 {
            self.snap_progress();
            return;
        }
        if !self.motion_active {
            self.last_motion_instant = Instant::now();
        }
        self.motion_active = true;
        self.motion_end_tick = unsafe { GetTickCount64() } + duration_ms as u64;
        if !self.high_res_timer_active {
            unsafe {
                let _ = timeBeginPeriod(1);
            }
            self.high_res_timer_active = true;
        }
        // 60 Hz (~16ms) in Full GPU mode, 30 Hz (~33ms) in Hybrid/CPU mode for balanced responsiveness.
        let interval_ms = match self.renderer.render_mode() {
            crate::platform::gpu_compute::ComputeMode::Gpu => 16,
            _ => 33,
        };
        unsafe {
            let _ = SetTimer(self.hwnd, MOTION_TIMER_ID, interval_ms, None);
        }
    }

    fn stop_motion(&mut self) {
        self.motion_active = false;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(self.hwnd, MOTION_TIMER_ID);
            }
        }
        if self.high_res_timer_active {
            unsafe {
                let _ = timeEndPeriod(1);
            }
            self.high_res_timer_active = false;
        }
    }

    fn on_motion_timer(&mut self) {
        if self.poll_pending_scan_completion() {
            return;
        }
        let dt = self.last_motion_instant.elapsed().as_secs_f32().clamp(0.001, 0.05);
        self.last_motion_instant = Instant::now();
        let damp = |speed: f32| 1.0 - (-speed * dt).exp();
        let mut keep_alive = false;

        // 1. Progress bar smooth easing (frame-rate independent up to 240 FPS)
        let target = self.target_progress();
        let delta = target - self.display_progress;
        if delta.abs() <= 0.0015 {
            self.display_progress = target;
        } else {
            self.display_progress += delta * damp(22.0);
            keep_alive = true;
        }

        // 2. Sidebar & Console Drawer list open/close 240 FPS animations
        let sb_target = if self.sidebar_collapsed { 0.0f32 } else { 1.0f32 };
        let sb_diff = sb_target - self.sidebar_anim_t;
        let mut layout_dirty = false;
        if sb_diff.abs() <= 0.008 {
            if (self.sidebar_anim_t - sb_target).abs() > f32::EPSILON {
                self.sidebar_anim_t = sb_target;
                layout_dirty = true;
            }
        } else {
            self.sidebar_anim_t += sb_diff * damp(18.0);
            layout_dirty = true;
            keep_alive = true;
        }

        let cs_target = if self.console_open { 1.0f32 } else { 0.0f32 };
        let cs_diff = cs_target - self.console_anim_t;
        if cs_diff.abs() <= 0.008 {
            if (self.console_anim_t - cs_target).abs() > f32::EPSILON {
                self.console_anim_t = cs_target;
                layout_dirty = true;
            }
        } else {
            self.console_anim_t += cs_diff * damp(18.0);
            layout_dirty = true;
            keep_alive = true;
        }

        if layout_dirty {
            self.compute_layout_internal();
            self.update_edit_position();
            self.update_search_edit_position();
            if self.fluent_sidebar_tab == TAB_SETTINGS && !self.settings_view.is_invalid() {
                self.position_settings_view(true);
            }
        }

        // 3. Settings page horizontal slide (WS_CHILD — no WS_EX_LAYERED so DWM preview works natively)
        if self.settings_anim_active && !self.settings_view.is_invalid() {
            let st_target = if self.settings_anim_opening { 1.0f32 } else { 0.0f32 };
            let rate = if self.settings_anim_opening { 8.5 } else { -11.0 };
            self.settings_anim_t = (self.settings_anim_t + rate * dt).clamp(0.0, 1.0);
            self.position_settings_view(true);
            if (self.settings_anim_t - st_target).abs() <= 0.01 {
                self.settings_anim_t = st_target;
                self.settings_anim_active = false;
                unsafe {
                    if !self.settings_anim_opening {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                            self.settings_view,
                            windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                        );
                    }
                }
            } else {
                keep_alive = true;
            }
        }

        // 4. Continuous flying-file & shimmer phase while a local or LAN transfer is active
        let (phase, anim_advances) = advance_transfer_anim(
            self.transfer_anim_phase,
            dt,
            self.running,
            self.paused,
            self.lan_ws.transfer_active,
            self.reduced_motion,
        );
        self.transfer_anim_phase = phase;
        if anim_advances {
            keep_alive = true;
        } else if self.fluent_sidebar_tab == TAB_LAN_TRANSFER
            && !self.reduced_motion
            && !self.is_minimized()
        {
            // Keep the subtle LAN discovery pulse breathing smoothly while the LAN page is visible.
            self.transfer_anim_phase = (self.transfer_anim_phase + dt * 0.9) % 1000.0;
            keep_alive = true;
        }
        let transfer_live = (self.running || self.lan_ws.transfer_active)
            && !self.reduced_motion;

        // 5. Direct2D GPU sidebar pill glide, page slide-up, and Fluent ContentDialog pop-in
        let pill_target = self.sidebar_pill_target_y();
        if pill_target > 0.0 && !self.reduced_motion {
            if self.nav_pill_y <= 0.0 {
                self.nav_pill_y = pill_target;
            } else {
                let pdiff = pill_target - self.nav_pill_y;
                if pdiff.abs() <= 0.35 {
                    self.nav_pill_y = pill_target;
                } else {
                    self.nav_pill_y += pdiff * damp(20.0);
                    keep_alive = true;
                }
            }
        }
        if self.page_anim_t < 1.0 && !self.reduced_motion {
            self.page_anim_t = (self.page_anim_t + dt * 6.0).min(1.0);
            if self.page_anim_t < 0.999 {
                keep_alive = true;
            }
        }
        if self.fluent_sidebar_tab == TAB_SETTINGS {
            if self
                .d2d_settings
                .tick_animations(dt, self.reduced_motion, &self.settings)
            {
                keep_alive = true;
            }
            self.d2d_settings
                .build_snapshot(self.layout.client, &self.settings);
        }
        // 5b. Win11-style 60 Hz inertial smooth scrolling (rail, list, and file-explorer panes)
        if !self.reduced_motion {
            let rdiff = self.rail_scroll_target - self.rail_scroll_offset;
            if rdiff.abs() > 0.4 {
                self.rail_scroll_offset += rdiff * damp(18.0);
                self.layout.rail_scroll_offset = self.rail_scroll_offset;
                self.composer_layout.rail_scroll_offset = self.rail_scroll_offset;
                keep_alive = true;
            } else if rdiff.abs() > 0.001 {
                self.rail_scroll_offset = self.rail_scroll_target;
                self.layout.rail_scroll_offset = self.rail_scroll_offset;
                self.composer_layout.rail_scroll_offset = self.rail_scroll_offset;
            }
            let ldiff = self.list_scroll_target - self.list_scroll_smooth;
            if ldiff.abs() > 0.04 {
                self.list_scroll_smooth += ldiff * damp(18.0);
                self.scroll_offset = self.list_scroll_smooth.round().max(0.0) as i32;
                keep_alive = true;
            } else if ldiff.abs() > 0.001 {
                self.list_scroll_smooth = self.list_scroll_target;
                self.scroll_offset = self.list_scroll_smooth.round().max(0.0) as i32;
            }
            for p in 0..2 {
                let st = &mut self.browser_panes[p];
                let bdiff = st.scroll_target - st.scroll_smooth;
                if bdiff.abs() > 0.04 {
                    st.scroll_smooth += bdiff * damp(18.0);
                    st.scroll = st.scroll_smooth.round().max(0.0) as usize;
                    keep_alive = true;
                } else if bdiff.abs() > 0.001 {
                    st.scroll_smooth = st.scroll_target;
                    st.scroll = st.scroll_smooth.round().max(0.0) as usize;
                }
            }
        }
        if self.modal_kind != crate::ui::renderer::FluentModalKind::None && self.modal_anim_t < 1.0 && !self.reduced_motion {
            self.modal_anim_t = (self.modal_anim_t + dt * 7.5).min(1.0);
            if self.modal_anim_t < 0.999 {
                keep_alive = true;
            }
        }

        // 6. Onboarding spotlight morph & breathing halo ring
        if self.onboarding_open && !self.reduced_motion {
            self.onboarding_pulse_phase = (self.onboarding_pulse_phase + dt * 0.85) % 1.0;
            let target_spot = self.onboarding_target_rect(self.onboarding_step);
            if theme::is_empty(self.onboarding_spotlight) {
                self.onboarding_spotlight = target_spot;
            } else {
                let f = damp(16.0);
                let lerp = |a: f32, b: f32| a + (b - a) * f;
                self.onboarding_spotlight = theme::rect(
                    lerp(self.onboarding_spotlight.left, target_spot.left),
                    lerp(self.onboarding_spotlight.top, target_spot.top),
                    lerp(self.onboarding_spotlight.right, target_spot.right),
                    lerp(self.onboarding_spotlight.bottom, target_spot.bottom),
                );
            }
            keep_alive = true;
        }

        // 6.5 File-list clear broom sweep & remove slide-out-right animations
        if let Some(remote) = &self.web_remote {
            for cmd in remote.drain_commands() {
                match cmd {
                    crate::net_transfer::web_remote::WebRemoteCommand::Pause => {
                        if self.running && !self.paused {
                            self.pause_operation();
                        }
                    }
                    crate::net_transfer::web_remote::WebRemoteCommand::Resume => {
                        if self.running && self.paused {
                            self.resume_operation();
                        }
                    }
                    crate::net_transfer::web_remote::WebRemoteCommand::Cancel => {
                        if self.running {
                            self.cancel_operation();
                        }
                    }
                    crate::net_transfer::web_remote::WebRemoteCommand::SetSpeedLimitMb(mb) => {
                        self.settings.speed_limit_bytes_per_sec = u64::from(mb) * 1024 * 1024;
                        self.invalidate();
                    }
                    crate::net_transfer::web_remote::WebRemoteCommand::StartTransfer(req) => {
                        if !self.running {
                            self.commit_clear_entries();
                            self.add_paths(&req.sources);
                            self.set_destination(&req.destination);
                            let is_move = req.mode == "move_verified";
                            self.transfer_mode = match req.mode.as_str() {
                                "diff_size_date" => TransferMode::DiffSizeDate,
                                "diff_newer" => TransferMode::DiffNewer,
                                "diff_no_overwrite" => TransferMode::DiffNoOverwrite,
                                "move_verified" => TransferMode::MoveOverwrite,
                                _ => TransferMode::CopyOverwrite,
                            };
                            self.options.verify = req.verify || req.mode == "copy_verify" || is_move;
                            self.options.conflict = match req.conflict.as_str() {
                                "rename" => ConflictPolicy::Rename,
                                "overwrite" => ConflictPolicy::Overwrite,
                                _ => ConflictPolicy::Skip,
                            };
                            self.start_operation(if is_move { JobKind::Move } else { JobKind::Copy });
                        }
                    }
                }
            }
        }
        if self.clear_anim_active {
            self.clear_anim_t = (self.clear_anim_t + dt / 1.10).min(1.0);
            if self.clear_anim_t >= 1.0 {
                self.clear_anim_active = false;
                self.clear_anim_t = 0.0;
                self.commit_clear_entries();
            } else {
                keep_alive = true;
            }
        }
        if !self.removing_rows.is_empty() {
            for r in &mut self.removing_rows {
                r.t = (r.t + dt / 0.45).min(1.0);
            }
            self.removing_rows.retain(|r| r.t < 1.0);
            if !self.removing_rows.is_empty() {
                keep_alive = true;
            }
        }
        if self.history_clear_anim_active {
            self.history_clear_anim_t = (self.history_clear_anim_t + dt / 1.10).min(1.0);
            if self.history_clear_anim_t >= 1.0 {
                self.history_clear_anim_active = false;
                self.history_clear_anim_t = 0.0;
                self.commit_history_clear(self.history_clear_mode);
            } else {
                keep_alive = true;
            }
        }
        if !self.history_removing_rows.is_empty() {
            for r in &mut self.history_removing_rows {
                r.t = (r.t + dt / 0.45).min(1.0);
            }
            self.history_removing_rows.retain(|r| r.t < 1.0);
            if !self.history_removing_rows.is_empty() {
                keep_alive = true;
            }
        }

        if self.completion_flash_t > 0.005 {
            self.completion_flash_t = (self.completion_flash_t - dt / 0.85).max(0.0);
            if self.completion_flash_t > 0.005 {
                keep_alive = true;
            }
        }

        let now = unsafe { GetTickCount64() };
        if !keep_alive
            || (!transfer_live
                && !self.onboarding_open
                && !self.clear_anim_active
                && self.removing_rows.is_empty()
                && !self.history_clear_anim_active
                && self.history_removing_rows.is_empty()
                && self.completion_flash_t <= 0.005
                && now >= self.motion_end_tick
                && !self.settings_anim_active
                && sb_diff.abs() <= 0.008
                && cs_diff.abs() <= 0.008
                && self.page_anim_t >= 0.999
                && self.modal_anim_t >= 0.999)
        {
            self.stop_motion();
        }
        if !self.is_minimized() {
            self.renderer.set_dirty_rect(None);
            self.invalidate();
        }
    }

    // ---- Strings (contracts 3.2/3.10) --------------------------------------------------------

    fn source_summary(&self) -> String {
        if self.entries.is_empty() {
            return crate::ui::i18n::t("ui.no_items").to_owned();
        }
        let total_bytes: u64 = self.entries.iter().map(|entry| entry.size).sum();
        let bytes_str = format_bytes_for_ui(total_bytes);
        let count_summary = if self.entries.len() == 1 {
            let tmpl = crate::ui::i18n::t("ui.item_single");
            if tmpl.contains("{}") {
                tmpl.replace("{}", &bytes_str)
            } else {
                format!("1 item \u{00B7} {bytes_str}")
            }
        } else {
            let tmpl = crate::ui::i18n::t("ui.items_count");
            if tmpl.contains("{}") {
                let count_str = self.entries.len().to_string();
                let once = tmpl.replacen("{}", &count_str, 1);
                once.replacen("{}", &bytes_str, 1)
            } else {
                format!("{} items \u{00B7} {bytes_str}", self.entries.len())
            }
        };
        if self.self_test_mode {
            return count_summary;
        }
        if self.entries.len() == 1 {
            format!("{}  ({count_summary})", self.entries[0].path)
        } else {
            format!(
                "{} (+{})  ({count_summary})",
                self.entries[0].path,
                self.entries.len() - 1
            )
        }
    }

    fn selection_summary(&self) -> String {
        let mut selected_count = 0usize;
        let mut selected_bytes = 0u64;
        let mut total_bytes = 0u64;
        for entry in &self.entries {
            total_bytes += entry.size;
            if entry.selected {
                selected_count += 1;
                selected_bytes += entry.size;
            }
        }
        if selected_count > 0 {
            let tmpl = crate::ui::i18n::t("ui.selection_summary");
            let s_bytes = format_bytes_for_ui(selected_bytes);
            let t_bytes = format_bytes_for_ui(total_bytes);
            if tmpl.contains("{}") {
                let s_count = selected_count.to_string();
                let p1 = tmpl.replacen("{}", &s_count, 1);
                let p2 = p1.replacen("{}", &s_bytes, 1);
                return p2.replacen("{}", &t_bytes, 1);
            }
            return format!(
                "{} selected \u{00B7} {} of {}",
                selected_count,
                s_bytes,
                t_bytes
            );
        }
        if self.entries.is_empty() {
            return crate::ui::i18n::t("ui.no_items").to_owned();
        }
        let total_bytes_str = format_bytes_for_ui(total_bytes);
        if self.entries.len() == 1 {
            let tmpl = crate::ui::i18n::t("ui.item_single");
            if tmpl.contains("{}") {
                tmpl.replace("{}", &total_bytes_str)
            } else {
                format!("1 item \u{00B7} {total_bytes_str}")
            }
        } else {
            let tmpl = crate::ui::i18n::t("ui.items_count");
            if tmpl.contains("{}") {
                let count_str = self.entries.len().to_string();
                let once = tmpl.replacen("{}", &count_str, 1);
                once.replacen("{}", &total_bytes_str, 1)
            } else {
                format!("{} items \u{00B7} {total_bytes_str}", self.entries.len())
            }
        }
    }







    fn run_elapsed_seconds(&self) -> u64 {
        if self.running && self.run_start_tick != 0 {
            // SAFETY: GetTickCount64 has no preconditions.
            return (unsafe { GetTickCount64() } - self.run_start_tick) / 1000;
        }
        self.last_elapsed_seconds
    }







    /// " · <first failure reason>" for the status detail line (empty when nothing was recorded).
    ///
    /// The reason is the engine's full diagnostic text: newlines are folded into " — " so the
    /// whole explanation stays on the main UI's one-line detail strip, and URL credentials are
    /// masked.
    fn failure_suffix(&self) -> String {
        let details = crate::core::engine::failure_details();
        match details.first() {
            Some(first) => {
                let flat: String = first
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" — ");
                let masked = crate::core::remote::mask_url_password(&flat);
                let mut s = format!(" \u{00B7} {}", masked);
                if details.len() > 1 {
                    s.push_str(&format!(" (+{})", details.len() - 1));
                }
                s
            }
            None => String::new(),
        }
    }

    fn show_info(&mut self, message: &str) {
        self.hide_tooltip();
        // Never surface a credential in a dialog, and keep real failures on the main UI too.
        let safe = crate::core::remote::mask_url_password(message);
        if looks_like_error(&safe) {
            self.result_text = safe.lines().next().unwrap_or_default().to_owned();
            self.invalidate();
        }
        if self.unattended {
            // A scheduled `/job=` run must never block on a modal dialog: log it instead.
            crate::platform::console::log_event("JOB", &safe);
            return;
        }
        if self.self_test_mode || self.hwnd.is_invalid() {
            // Headless self-test: never block on a modal dialog; the self-test fails instead.
            return;
        }
        // Icon-less message box on purpose: notification icons play the Windows system sound and
        // would violate the no-sound policy (PH2-2).
        dialogs::show_info(self.hwnd, &safe);
    }

    // ---- Tooltips (t9 / contract 3.2, 3.8) ---------------------------------------------------

    fn create_tooltip(&mut self) {
        if !self.tooltip.is_invalid() {
            return;
        }
        let class_name = w!("tooltips_class32");
        // SAFETY: the tooltip class is a documented system class; the window owns the tooltip.
        let tooltip = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                class_name,
                PCWSTR::null(),
                ws(&[WS_POPUP.0, TTS_ALWAYSTIP, TTS_NOPREFIX]),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                Some(&self.hwnd),
                None,
                self.instance,
                None,
            )
        };
        let Ok(tooltip) = tooltip else {
            return;
        };
        self.tooltip = tooltip;
        let mut tool = TTTOOLINFOW::default();
        tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
        tool.uFlags = TOOLTIP_FLAGS(TTF_IDISHWND.0 | TTF_TRACK.0 | TTF_ABSOLUTE.0);
        tool.hwnd = self.hwnd;
        tool.uId = self.hwnd.0 as usize;
        tool.lpszText = PWSTR::null();
        // SAFETY: the tooltip and tool record are live for the call.
        self.tooltip_tool_added = unsafe {
            SendMessageW(
                self.tooltip,
                TTM_ADDTOOLW,
                WPARAM(0),
                LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
            )
            .0 != 0
        };
        // SAFETY: the tooltip is live; the width and delays are in milliseconds/pixels.
        unsafe {
            let _ = SendMessageW(
                self.tooltip,
                TTM_SETMAXTIPWIDTH,
                WPARAM(0),
                LPARAM(theme::px(640.0, self.dpi) as isize),
            );
            let _ = SendMessageW(
                self.tooltip,
                TTM_SETDELAYTIME,
                WPARAM(TTDT_INITIAL as usize),
                LPARAM(300),
            );
            let _ = SendMessageW(
                self.tooltip,
                TTM_SETDELAYTIME,
                WPARAM(TTDT_AUTOPOP as usize),
                LPARAM(20000),
            );
        }
    }

    fn hide_tooltip(&mut self) {
        if !self.tooltip.is_invalid() && self.tooltip_visible && self.tooltip_tool_added {
            let mut tool = TTTOOLINFOW::default();
            tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
            tool.uFlags = TOOLTIP_FLAGS(TTF_IDISHWND.0 | TTF_TRACK.0 | TTF_ABSOLUTE.0);
            tool.hwnd = self.hwnd;
            tool.uId = self.hwnd.0 as usize;
            // SAFETY: the tooltip and tool record are live for the call.
            unsafe {
                let _ = SendMessageW(
                    self.tooltip,
                    TTM_TRACKACTIVATE,
                    WPARAM(0),
                    LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
                );
            }
        }
        self.tooltip_visible = false;
    }

    fn tooltip_allowed(&self) -> bool {
        !self.tooltip.is_invalid()
            && self.tooltip_tool_added
            && !self.settings_open
            && !self.closing
            && self.pressed == UiHit::None
            && unsafe { IsWindowEnabled(self.hwnd) }.as_bool()
    }

    fn summary_rect_dip(&self) -> D2D_RECT_F {
        if theme::is_empty(self.layout.command_row)
            || theme::width(self.layout.command_row) < theme::K_COMMAND_ROW_SUMMARY_MIN_WIDTH
        {
            return theme::EMPTY_RECT;
        }
        let top = self.layout.command_row.top
            + (theme::height(self.layout.command_row) - theme::TEXT_CAPTION.line_height) * 0.5;
        theme::rect(
            self.layout.clear_button.right + theme::SPACE_4,
            top,
            self.layout.command_row.right,
            top + theme::TEXT_CAPTION.line_height,
        )
    }

    fn update_tooltip(&mut self, pixel: POINT) {
        self.last_mouse_pixel = pixel;
        if !self.tooltip_allowed() {
            self.hide_tooltip();
            return;
        }
        self.compute_layout_internal();
        self.update_tooltip_for_layout(pixel);
    }

    fn update_tooltip_for_layout(&mut self, pixel: POINT) {
        self.last_mouse_pixel = pixel;
        let dip = self.renderer.pixel_to_dip(pixel);

        let mut measure_text = String::new();
        let mut display_text = String::new();
        let mut available = 0.0f32;
        let mut caption = false;
        let mut has_target = false;

        if self.hovered == UiHit::LanDestPath && self.fluent_sidebar_tab == TAB_LAN_TRANSFER {
            let full_dir = self.lan_ws.receive_dir.to_string_lossy().into_owned();
            if !full_dir.is_empty() {
                measure_text = full_dir.clone();
                display_text = full_dir;
                available = 1.0;
                caption = true;
                has_target = true;
            }
        } else if self.hovered == UiHit::List
            && self.hovered_row >= 0
            && (self.hovered_row as usize) < self.entries.len()
            && !theme::is_empty(self.layout.list_header_name)
        {
            let mut row = RowView::default();
            self.get_row(self.hovered_row as usize, &mut row);
            measure_text = row.name.clone();
            display_text = if row.full_path.is_empty() {
                row.name.clone()
            } else {
                row.full_path.clone()
            };
            // The renderer starts the Name text after the 12-DIP glyph.
            available = theme::width(self.layout.list_header_name) - theme::K_GLYPH_SIZE;
            caption = false;
            has_target = available > 8.0 && !measure_text.is_empty();
        } else {
            let summary = self.summary_rect_dip();
            if !theme::is_empty(summary) && theme::contains(summary, dip.x, dip.y) {
                measure_text = self.selection_summary();
                display_text = measure_text.clone();
                available = theme::width(summary);
                caption = true;
                has_target = available > 8.0 && !measure_text.is_empty();
            } else if !theme::is_empty(self.layout.detail_text)
                && theme::contains(self.layout.detail_text, dip.x, dip.y)
            {
                measure_text = self.progress_detail_for_model(theme::width(self.layout.state_text));
                display_text = measure_text.clone();
                available = theme::width(self.layout.detail_text);
                caption = true;
                has_target = available > 8.0 && !measure_text.is_empty();
            }
        }

        // Measurement is cached by (text, available width, style) so mouse moves do not rebuild a
        // DirectWrite layout unless the hovered content or the layout actually changed.
        if !has_target {
            self.tooltip_measured = false;
            self.hide_tooltip();
            return;
        }
        let need_measure = !self.tooltip_measured
            || measure_text != self.tooltip_measure
            || (available - self.tooltip_available).abs() > 0.5
            || caption != self.tooltip_caption;
        if need_measure {
            let mut natural = 0.0f32;
            self.tooltip_measured =
                self.renderer
                    .measure_text_width(&measure_text, caption, &mut natural);
            self.tooltip_truncated = self.tooltip_measured && natural > available + 0.5;
            self.tooltip_measure = measure_text;
            self.tooltip_available = available;
            self.tooltip_caption = caption;
        }
        if !self.tooltip_measured || !self.tooltip_truncated || display_text.is_empty() {
            self.hide_tooltip();
            return;
        }

        self.tooltip_text = display_text;
        let mut screen = pixel;
        // SAFETY: the window is live; the point is converted in place.
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut screen);
        }
        let offset_x = theme::px(16.0, self.dpi);
        let offset_y = theme::px(20.0, self.dpi);
        let text_wide = to_wide(&self.tooltip_text);
        let mut tool = TTTOOLINFOW::default();
        tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
        tool.uFlags = TOOLTIP_FLAGS(TTF_IDISHWND.0 | TTF_TRACK.0 | TTF_ABSOLUTE.0);
        tool.hwnd = self.hwnd;
        tool.uId = self.hwnd.0 as usize;
        tool.lpszText = PWSTR(text_wide.as_ptr() as *mut u16);
        // SAFETY: the tooltip and tool record are live for the call; the text is copied by the
        // tooltip before this function returns.
        unsafe {
            let _ = SendMessageW(
                self.tooltip,
                TTM_UPDATETIPTEXTW,
                WPARAM(0),
                LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
            );
            let x = screen.x + offset_x;
            let y = screen.y + offset_y;
            let packed = ((x as u16 as u32) & 0xFFFF) | (((y as u16 as u32) & 0xFFFF) << 16);
            let _ = SendMessageW(
                self.tooltip,
                TTM_TRACKPOSITION,
                WPARAM(0),
                LPARAM(packed as i32 as isize),
            );
            // Re-activate only when the tracking tooltip is not currently visible (for example
            // after its auto-pop delay): updating an active tooltip would flicker.
            if !self.tooltip_visible || !IsWindowVisible(self.tooltip).as_bool() {
                let _ = SendMessageW(
                    self.tooltip,
                    TTM_TRACKACTIVATE,
                    WPARAM(1),
                    LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
                );
            }
        }
        self.tooltip_visible = true;
    }

    fn refresh_tooltip(&mut self) {
        if self.tooltip_visible {
            let pixel = self.last_mouse_pixel;
            self.update_tooltip(pixel);
        }
    }
}





// ---------------------------------------------------------------------------------------------
// Hit testing (port of `MainWindow::HitTest`)
// ---------------------------------------------------------------------------------------------

/// Hit-tests the Fluent shell: caption buttons, then whichever page is on screen.
///
/// The legacy form controls are only reachable through the composer page, so a control the user
/// cannot see is never a click target.
fn hit_test_layout(window: &MainWindow, layout: &Layout, dip_x: f32, dip_y: f32) -> HitResult {
    let mut result = HitResult::default();
    if window.startup_preparing {
        return result;
    }
    let contains = |rect: D2D_RECT_F| theme::contains(rect, dip_x, dip_y);

    // Self-drawn caption buttons come first: they sit above every page.
    for (rect, hit) in [
        (layout.caption_close, UiHit::CaptionClose),
        (layout.caption_maximize, UiHit::CaptionMaximize),
        (layout.caption_minimize, UiHit::CaptionMinimize),
    ] {
        if contains(rect) {
            result.hit = hit;
            return result;
        }
    }
    if layout.sidebar_visible
        && !theme::is_empty(layout.sidebar_devices_viewport)
        && contains(layout.sidebar_devices_viewport)
    {
        let vp = layout.sidebar_devices_viewport;
        let row_h = 40.0f32;
        let step_h = 43.0f32;
        let visible_cap = ((theme::height(vp) + 3.0) / step_h).floor().max(1.0) as usize;
        let total_devs = window.fluent_devices().len();
        let max_scroll = total_devs.saturating_sub(visible_cap);
        let scroll = window.sidebar_devices_scroll.min(max_scroll);
        for vis_i in 0..visible_cap {
            let dev_idx = scroll + vis_i;
            if dev_idx >= total_devs {
                break;
            }
            let rt = vp.top + (vis_i as f32) * step_h;
            let rb = rt + row_h;
            if dip_y >= rt && dip_y <= rb {
                result.hit = UiHit::SidebarDeviceIdx(dev_idx);
                return result;
            }
        }
    }

    if window.fluent_sidebar_tab != TAB_SETTINGS {
        if contains(layout.sidebar_hamburger) {
            result.hit = UiHit::SidebarHamburger;
            return result;
        }
    }
    if contains(layout.app_menu_button) {
        result.hit = UiHit::AppMenuOverflow;
        return result;
    }
    if window.search_open && window.fluent_sidebar_tab != TAB_SETTINGS {
        let hit_count = window.search_hits.len().min(layout.search_rows.len());
        for i in 0..hit_count {
            if contains(layout.search_rows[i]) {
                result.hit = UiHit::SearchResult(i);
                return result;
            }
        }
        let rows_to_show = hit_count.max(1);
        let panel = theme::rect(
            layout.search_panel.left,
            layout.search_panel.top,
            layout.search_panel.right,
            layout.search_rows[rows_to_show - 1].bottom + 8.0,
        );
        if contains(panel) {
            result.hit = UiHit::None;
            return result;
        }
    }

    if window.console_open && !theme::is_empty(layout.console_drawer) {
        if contains(layout.console_btn_close) {
            result.hit = UiHit::ConsoleDrawerClose;
            return result;
        }
        if contains(layout.console_btn_clear) {
            result.hit = UiHit::ConsoleDrawerClear;
            return result;
        }
        if contains(layout.console_btn_copy) {
            result.hit = UiHit::ConsoleDrawerCopy;
            return result;
        }
        if contains(layout.console_btn_native) {
            result.hit = UiHit::ConsoleDrawerNative;
            return result;
        }
        if contains(layout.console_drawer) {
            result.hit = UiHit::None;
            return result;
        }
    }

    if window.fluent_sidebar_tab != TAB_SETTINGS && contains(layout.search_box) {
        result.hit = UiHit::SearchBox;
        return result;
    }

    if layout.sidebar_visible {
        for (rect, hit) in [
            (layout.sidebar_nav_transfers, UiHit::SidebarNavTransfers),
            (layout.sidebar_nav_transfers_sub, UiHit::SidebarNavTransfersSub),
            (layout.sidebar_nav_history, UiHit::SidebarNavHistory),
            (layout.sidebar_nav_sites, UiHit::SidebarNavSites),
            (layout.sidebar_nav_lan, UiHit::SidebarNavLan),
            (layout.sidebar_nav_lan_sub, UiHit::SidebarNavLanSub),
            (layout.sidebar_device_pc, UiHit::SidebarDevicePc),
            (layout.sidebar_device_t7, UiHit::SidebarDeviceT7),
            (layout.sidebar_add_mount, UiHit::SidebarAddMount),
            (layout.sidebar_manage_sites, UiHit::SidebarManageSites),
            (layout.sidebar_drive_card, UiHit::SidebarDriveCard),
            (layout.sidebar_settings, UiHit::SidebarSettings),
        ] {
            if contains(rect) {
                result.hit = hit;
                return result;
            }
        }
        let all_mounts = window.all_mounts();
        let mount_count = all_mounts.len();
        for (slot, rect) in layout.sidebar_mount_rows.iter().enumerate() {
            let idx = window.mount_scroll + slot;
            if idx < mount_count && contains(*rect) {
                let disabled = all_mounts
                    .get(idx)
                    .map(|(s, _)| {
                        crate::core::remote::browse::pro_required_reason(s, window.is_pro())
                            .is_some()
                    })
                    .unwrap_or(false);
                if !disabled && contains(layout.sidebar_mount_actions[slot]) {
                    result.hit = UiHit::SidebarMountAction(idx);
                } else {
                    result.hit = UiHit::SidebarMount(idx);
                }
                return result;
            }
        }
    }

    if window.fluent_sidebar_tab != TAB_SETTINGS {
        if window.running
            && !theme::is_empty(layout.footer_mini_pause)
            && contains(layout.footer_mini_pause)
        {
            result.hit = UiHit::FooterMiniPause;
            return result;
        }
        if !theme::is_empty(layout.footer_speed_pill) && contains(layout.footer_speed_pill) {
            result.hit = UiHit::FooterSpeedLimit;
            return result;
        }
    }

    if window.composer_open {
        return hit_test_composer(window, layout, dip_x, dip_y);
    }

    if window.fluent_sidebar_tab == TAB_REMOTE_SITES {
        let vis = crate::ui::remote_protocol_ui::ProtocolFieldVisibility::for_protocol(
            &window.site_ws.draft.protocol,
        );
        for (idx, row_rc) in layout.sites_rows.iter().enumerate() {
            if idx < window.saved_mounts_cache.len() && contains(*row_rc) {
                result.hit = UiHit::SiteSelect(idx);
                return result;
            }
        }
        if contains(layout.sites_btn_new) {
            result.hit = UiHit::SiteNew;
            return result;
        }
        if window.site_ws.selected_idx >= 0
            && (window.site_ws.selected_idx as usize) < window.saved_mounts_cache.len()
            && contains(layout.sites_btn_delete)
        {
            result.hit = UiHit::SiteDelete;
            return result;
        }
        for (i, tab_rc) in layout.sites_tabs.iter().enumerate() {
            if contains(*tab_rc) {
                result.hit = UiHit::SiteTab(i as u8);
                return result;
            }
        }
        if window.site_ws.active_tab == 0 {
            if contains(layout.site_proto_btn) {
                result.hit = UiHit::SiteProtoNext;
                return result;
            }
            if window.site_ws.draft.protocol == "unc" {
                if contains(layout.site_smb_rescan) {
                    result.hit = UiHit::SiteSmbRescan;
                    return result;
                }
                for (idx, row_rc) in layout.site_smb_rows.iter().enumerate() {
                    if idx < window.site_ws.smb_hosts.len() && contains(*row_rc) {
                        result.hit = UiHit::SiteSmbSelect(idx);
                        return result;
                    }
                }
            }
            if vis.show_credentials && contains(layout.site_pass_eye) {
                result.hit = UiHit::SitePassEye;
                return result;
            }
            if vis.show_passive {
                if contains(layout.site_chk_passive) {
                    result.hit = UiHit::SitePassiveToggle;
                    return result;
                }
                if contains(layout.site_chk_anon) {
                    result.hit = UiHit::SiteAnonToggle;
                    return result;
                }
            }
            if vis.show_untrusted_cert && contains(layout.site_chk_untrusted) {
                result.hit = UiHit::SiteUntrustedToggle;
                return result;
            }
            if window.site_ws.draft.protocol == "unc" {
                if contains(layout.site_chk_unc_auth) {
                    result.hit = UiHit::SiteUncAuthToggle;
                    return result;
                }
                if window.site_ws.unc_custom_auth && contains(layout.site_unc_pass_eye) {
                    result.hit = UiHit::SitePassEye;
                    return result;
                }
            }
        } else if window.site_ws.active_tab == 1 {
            if contains(layout.site_btn_ip_ver) {
                result.hit = UiHit::SiteIpVerNext;
                return result;
            }
            if contains(layout.site_chk_keepalive) {
                result.hit = UiHit::SiteKeepaliveToggle;
                return result;
            }
            if vis.show_tls {
                if contains(layout.site_btn_min_tls) {
                    result.hit = UiHit::SiteMinTlsNext;
                    return result;
                }
                if contains(layout.site_btn_max_tls) {
                    result.hit = UiHit::SiteMaxTlsNext;
                    return result;
                }
                if contains(layout.site_chk_reuse_tls) {
                    result.hit = UiHit::SiteReuseTlsToggle;
                    return result;
                }
            }
            if vis.show_ssh_host_key {
                if contains(layout.site_btn_host_key) {
                    result.hit = UiHit::SiteHostKeyNext;
                    return result;
                }
                if contains(layout.site_chk_known_hosts) {
                    result.hit = UiHit::SiteKnownHostsToggle;
                    return result;
                }
            }
        } else {
            if contains(layout.site_btn_charset) {
                result.hit = UiHit::SiteCharsetNext;
                return result;
            }
            if contains(layout.site_chk_cache_dir) {
                result.hit = UiHit::SiteCacheDirToggle;
                return result;
            }
            if contains(layout.site_btn_xfer_mode) {
                result.hit = UiHit::SiteXferModeNext;
                return result;
            }
            if contains(layout.site_btn_buffer) {
                result.hit = UiHit::SiteBufferNext;
                return result;
            }
        }
        if contains(layout.site_btn_save) {
            result.hit = UiHit::SiteSave;
            return result;
        }
        let pro_ok = !vis.requires_pro || window.is_pro();
        if !window.site_ws.testing && pro_ok && contains(layout.site_btn_test) {
            result.hit = UiHit::SiteTest;
            return result;
        }
        if pro_ok && contains(layout.site_btn_mount) {
            result.hit = UiHit::SiteMount;
            return result;
        }
        return result;
    }

    if window.fluent_sidebar_tab == TAB_LAN_TRANSFER {
        if window.lan_peer_drop_page_open && window.lan_ws.p2p_live {
            if contains(layout.lan_drop_disconnect) {
                result.hit = UiHit::LanDropDisconnect;
                return result;
            }
            if contains(layout.lan_drop_add_files) {
                result.hit = UiHit::LanDropAddFiles;
                return result;
            }
            if contains(layout.lan_drop_add_folder) {
                result.hit = UiHit::LanDropAddFolder;
                return result;
            }
            return result;
        }
        if !window.lan_ws.firewall.allowed && contains(layout.lan_btn_fix_firewall) {
            result.hit = UiHit::LanFixFirewall;
            return result;
        }
        if !window.lan_ws.transfer_active && contains(layout.lan_btn_refresh_network) {
            result.hit = UiHit::LanRefreshNetwork;
            return result;
        }
        if window.lan_ws.incoming_offer.is_some() {
            if contains(layout.lan_btn_offer_accept) {
                result.hit = UiHit::LanOfferAccept;
                return result;
            }
            if contains(layout.lan_btn_offer_decline) {
                result.hit = UiHit::LanOfferDecline;
                return result;
            }
            if contains(layout.lan_btn_offer_trust) {
                result.hit = UiHit::LanOfferTrust;
                return result;
            }
        }
        for (idx, row_rc) in layout.lan_peer_rows.iter().enumerate() {
            if idx < window.lan_ws.peers.len() && contains(*row_rc) {
                result.hit = UiHit::LanSelectPeer(idx);
                return result;
            }
        }
        if contains(layout.lan_tab_send) {
            result.hit = UiHit::LanTabSend;
            return result;
        }
        if contains(layout.lan_tab_receive) {
            result.hit = UiHit::LanTabReceive;
            return result;
        }
        if window.lan_ws.active_right_tab == crate::ui::renderer::LanRightTab::Send {
            if contains(layout.lan_btn_add_files) {
                result.hit = UiHit::LanAddFiles;
                return result;
            }
            if contains(layout.lan_btn_add_folder) {
                result.hit = UiHit::LanAddFolder;
                return result;
            }
            if contains(layout.lan_btn_clear_files) {
                result.hit = UiHit::LanClearFiles;
                return result;
            }
            if contains(layout.lan_btn_send) {
                result.hit = UiHit::LanSend;
                return result;
            }
            if contains(layout.lan_btn_share_code) {
                result.hit = UiHit::LanShareCode;
                return result;
            }
            if !window.lan_ws.transfer_active && contains(layout.lan_drop_area) {
                if window.lan_ws.queued_paths.is_empty() {
                    result.hit = UiHit::LanDropZone;
                    return result;
                }
                let list_box = layout.lan_drop_area;
                let max_rows =
                    ((theme::height(list_box) - 8.0) / 24.0).floor().max(1.0) as usize;
                let rel_y = dip_y - (list_box.top + 4.0);
                if rel_y >= 0.0 {
                    let idx = (rel_y / 24.0).floor() as usize;
                    if idx < window.lan_ws.queued_paths.len().min(max_rows) {
                        if dip_x >= list_box.right - 28.0 {
                            result.hit = UiHit::LanQueuedRemove(idx);
                        } else {
                            result.hit = UiHit::LanQueuedToggle(idx);
                        }
                        return result;
                    }
                }
            }
        } else if contains(layout.lan_btn_enter_code) {
            result.hit = UiHit::LanEnterCode;
            return result;
        }
        if !window.lan_ws.transfer_active && contains(layout.lan_btn_mode_toggle) && window.lan_ws.incoming_offer.is_none() {
            result.hit = UiHit::LanToggleMode;
            return result;
        }
        if !theme::is_empty(layout.lan_btn_open_dest) && contains(layout.lan_btn_open_dest) {
            result.hit = UiHit::LanOpenDest;
            return result;
        }
        if contains(layout.lan_btn_pick_dest) {
            result.hit = UiHit::LanPickDest;
            return result;
        }
        if !theme::is_empty(layout.lan_dest_path_rect) && contains(layout.lan_dest_path_rect) {
            result.hit = UiHit::LanDestPath;
            return result;
        }
        return result;
    }

    if window.fluent_sidebar_tab == TAB_HISTORY && !window.history_rows.is_empty() {
        let card = layout.fluent_empty_zone;
        if contains(card) {
            let row_h = theme::K_FLUENT_QUEUE_ROW_HEIGHT;
            let rows = ((theme::height(card) - 16.0) / row_h).floor().max(0.0) as usize;
            let rel_y = dip_y - (card.top + 8.0);
            if rel_y >= 0.0 {
                let idx = (rel_y / row_h).floor() as usize;
                if idx < window.history_rows.len().min(rows) {
                    let top = card.top + 8.0 + idx as f32 * row_h;
                    let open_btn = theme::rect(card.right - 134.0, top + 14.0, card.right - 14.0, top + 42.0);
                    if !window.history_rows[idx].target_path.is_empty() && contains(open_btn) {
                        result.hit = UiHit::HistoryOpenExplorer(idx);
                    } else {
                        result.hit = UiHit::HistoryRow(idx);
                    }
                    return result;
                }
            }
        }
    }

    if window.fluent_sidebar_tab == TAB_BROWSER {
        if window.browser_dual_pane && contains(layout.browser_splitter) {
            result.hit = UiHit::BrowserSplitter;
            return result;
        }
        if contains(layout.browser_show_hidden) {
            result.hit = UiHit::BrowserToggleHidden;
            return result;
        }
        if contains(layout.browser_dual_toggle) {
            result.hit = UiHit::BrowserDualToggle;
            return result;
        }
        let active_p = window.active_browser_pane();
        let active_st = &window.browser_panes[active_p];
        let active_disabled = matches!(
            &active_st.source,
            Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
            if crate::core::remote::browse::pro_required_reason(site, window.is_pro()).is_some()
        );
        if window.browser_dual_pane {
            let other_st = &window.browser_panes[1 - active_p];
            let other_disabled = matches!(
                &other_st.source,
                Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                if crate::core::remote::browse::pro_required_reason(site, window.is_pro()).is_some()
            );
            let can_transfer = !window.running
                && !active_disabled
                && !other_disabled
                && !other_st.path.trim().is_empty()
                && (!active_st.selected_set.is_empty()
                    || active_st.selected >= 0
                    || !active_st.path.is_empty());
            if can_transfer && contains(layout.browser_dual_copy) {
                result.hit = UiHit::BrowserDualCopy;
                return result;
            }
            if can_transfer && contains(layout.browser_dual_move) {
                result.hit = UiHit::BrowserDualMove;
                return result;
            }
            if contains(layout.browser_dual_swap) {
                result.hit = UiHit::BrowserDualSwap;
                return result;
            }
        } else {
            if contains(layout.browser_dest_change) {
                result.hit = UiHit::BrowserDestChange;
                return result;
            }
            if !window.destination.trim().is_empty() && contains(layout.browser_dest_clear) {
                result.hit = UiHit::BrowserDestClear;
                return result;
            }
            if !active_disabled {
                if window.pane_can_go_up(active_p) && contains(layout.browser_up) {
                    result.hit = UiHit::BrowserUp;
                    return result;
                }
                if !active_st.loading && contains(layout.browser_refresh) {
                    result.hit = UiHit::BrowserRefresh;
                    return result;
                }
                if (!active_st.selected_set.is_empty()
                    || active_st.selected >= 0
                    || !active_st.path.is_empty())
                    && contains(layout.browser_add_transfer)
                {
                    result.hit = UiHit::BrowserAddTransfer;
                    return result;
                }
                if !active_st.path.is_empty() && contains(layout.browser_set_dest) {
                    result.hit = UiHit::BrowserSetDest;
                    return result;
                }
            }
        }

        let pane_count = if window.browser_dual_pane { 2 } else { 1 };
        for pane_idx in 0..pane_count {
            let pl = &layout.browser_panes[pane_idx];
            // In single-pane mode, `pl.crumbs` sits above `pl.bounds` (the file table),
            // so allow hits inside either `pl.bounds` or `pl.crumbs` (breadcrumbs + pencil button).
            if !contains(pl.bounds) && (theme::is_empty(pl.crumbs) || !contains(pl.crumbs)) {
                continue;
            }
            let st = &window.browser_panes[pane_idx];
            let disabled = matches!(
                &st.source,
                Some(crate::ui::mounts::BrowserSource::Mount { site, .. })
                if crate::core::remote::browse::pro_required_reason(site, window.is_pro()).is_some()
            );
            if window.browser_dual_pane {
                if contains(pl.drive_picker) {
                    result.hit = UiHit::BrowserPaneDrivePicker(pane_idx);
                    return result;
                }
                if !disabled && window.pane_can_go_up(pane_idx) && contains(pl.btn_up) {
                    result.hit = UiHit::BrowserPaneUp(pane_idx);
                    return result;
                }
                if !disabled && !st.loading && contains(pl.btn_refresh) {
                    result.hit = UiHit::BrowserPaneRefresh(pane_idx);
                    return result;
                }
            }
            if !disabled {
                if st.filter_open
                    && !theme::is_empty(pl.filter_clear)
                    && contains(pl.filter_clear)
                {
                    result.hit = UiHit::BrowserFilterClear(pane_idx);
                    return result;
                }
                if !st.path_editing && !theme::is_empty(pl.crumbs) && contains(pl.crumbs) {
                    if !theme::is_empty(pl.crumbs_edit_btn) && contains(pl.crumbs_edit_btn) {
                        result.hit = UiHit::BrowserEditPath(pane_idx);
                        return result;
                    }
                    if !st.path.is_empty() {
                        let is_remote = matches!(
                            st.source,
                            Some(crate::ui::mounts::BrowserSource::Mount { .. })
                        );
                        let (title, _, _) = window.pane_title_subtitle(pane_idx);
                        let root_label = match &st.source {
                            Some(crate::ui::mounts::BrowserSource::Local { .. }) => "",
                            _ => title.as_str(),
                        };
                        let crumbs = crate::core::browser::breadcrumb_segments(
                            root_label, &st.path, is_remote,
                        );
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
                        let rects = crate::ui::layout::compute_crumb_rects(crumbs_inner, &crumbs);
                        for (seg_idx, rect) in rects.iter().enumerate() {
                            if contains(*rect) {
                                result.hit = UiHit::BrowserCrumb(pane_idx, seg_idx);
                                return result;
                            }
                        }
                    }
                    result.hit = UiHit::BrowserCrumbsEmpty(pane_idx);
                    return result;
                }
                if contains(pl.col_check) {
                    result.hit = UiHit::BrowserPaneSelectAll(pane_idx);
                    return result;
                }
                if contains(pl.col_name) {
                    result.hit = UiHit::BrowserPaneSort(pane_idx, 0);
                    return result;
                }
                if contains(pl.col_size) {
                    result.hit = UiHit::BrowserPaneSort(pane_idx, 1);
                    return result;
                }
                if contains(pl.col_modified) {
                    result.hit = UiHit::BrowserPaneSort(pane_idx, 2);
                    return result;
                }
                if !st.loading && st.error.is_empty() {
                    for slot in 0..pl.visible_rows {
                        let idx = st.scroll + slot;
                        if idx < st.entries.len() && contains(pl.rows[slot]) {
                            if dip_x >= pl.col_check.left && dip_x <= pl.col_check.right {
                                result.hit = UiHit::BrowserPaneRowCheck(pane_idx, idx);
                            } else {
                                result.hit = UiHit::BrowserPaneRow(pane_idx, idx);
                            }
                            return result;
                        }
                    }
                }
            }
            if window.browser_dual_pane {
                result.hit = UiHit::BrowserPaneActivate(pane_idx);
            }
            return result;
        }
        return result;
    }

    // Dashboard page. Pause/Cancel only exist while a run is live; drawing an inert button that
    // swallows clicks would be a fake control.
    if contains(layout.new_transfer_btn) {
        result.hit = UiHit::NewTransfer;
        return result;
    }
    if window.entries.is_empty() && !window.running && window.fluent_sidebar_tab == TAB_TRANSFERS {
        if contains(layout.fluent_empty_add_files) {
            result.hit = UiHit::EmptyAddFiles;
            return result;
        }
        if contains(layout.fluent_empty_add_folder) {
            result.hit = UiHit::EmptyAddFolder;
            return result;
        }
        if contains(layout.fluent_empty_add_remote) {
            result.hit = UiHit::EmptyAddRemote;
            return result;
        }
        if contains(layout.fluent_empty_share_code) {
            result.hit = UiHit::EmptyShareCode;
            return result;
        }
    }
    if !window.entries.is_empty() && contains(layout.active_card_graph_toggle) {
        result.hit = UiHit::ActiveGraphToggle;
        return result;
    }
    if window.running {
        if contains(layout.active_card_pause) {
            result.hit = UiHit::ActivePause;
            return result;
        }
        if contains(layout.active_card_cancel) {
            result.hit = UiHit::ActiveCancel;
            return result;
        }
    } else if !window.entries.is_empty() && contains(layout.active_card_cancel) {
        result.hit = UiHit::ActiveCancel;
        return result;
    } else if !window.last_failed_sources.is_empty() && contains(layout.active_card_retry_failed) {
        result.hit = UiHit::ActiveRetryFailed;
        return result;
    } else if !matches!(window.current_job_status(), JobStatus::Failed { .. })
        && !window.entries.is_empty()
        && contains(layout.active_card_pause)
    {
        result.hit = UiHit::ActivePause;
        return result;
    } else if matches!(window.current_job_status(), JobStatus::Failed { .. })
        && !window.failure_troubleshooting_hint(&window.last_failure_reason).is_empty()
        && contains(layout.active_card_error_toggle)
    {
        result.hit = UiHit::ActiveErrorToggle;
        return result;
    }
    // Only the queue rows the layout actually shows are cancelling targets.
    let visible = window
        .fluent_queue_rows()
        .len()
        .min(layout.queue_rows_visible.max(0) as usize);
    for (index, (rect, hit)) in [
        (layout.queue_cancel_0, UiHit::QueueCancel0),
        (layout.queue_cancel_1, UiHit::QueueCancel1),
        (layout.queue_cancel_2, UiHit::QueueCancel2),
    ]
    .into_iter()
    .enumerate()
    {
        if index < visible && contains(rect) {
            result.hit = hit;
            return result;
        }
    }
    result
}

/// Composer page: its own close control plus the legacy form controls mapped into the sheet.
fn hit_test_composer(window: &MainWindow, layout: &Layout, dip_x: f32, dip_y: f32) -> HitResult {
    let mut result = HitResult::default();
    if theme::contains(layout.composer_close, dip_x, dip_y) {
        result.hit = UiHit::ComposerClose;
        return result;
    }
    let sheet = layout.composer_sheet;
    let header = theme::K_FLUENT_COMPOSER_HEADER_HEIGHT;
    if !theme::contains(
        theme::rect(sheet.left, sheet.top + header, sheet.right, sheet.bottom),
        dip_x,
        dip_y,
    ) {
        return result;
    }
    hit_test_legacy(
        window,
        &window.composer_layout,
        dip_x - sheet.left,
        dip_y - sheet.top - header,
    )
}

/// The legacy form/list/rail hit test, unchanged; it is now only reachable inside the composer.
fn hit_test_legacy(window: &MainWindow, layout: &Layout, dip_x: f32, dip_y: f32) -> HitResult {
    let mut result = HitResult::default();
    let contains = |rect: D2D_RECT_F| theme::contains(rect, dip_x, dip_y);

    // Command row: disabled buttons are not hit targets (contract 3.3).
    if !window.running {
        if contains(layout.add_files) {
            result.hit = UiHit::AddFiles;
            return result;
        }
        if contains(layout.add_folder) {
            result.hit = UiHit::AddFolder;
            return result;
        }
        if window.any_selected() && contains(layout.remove_button) {
            result.hit = UiHit::Remove;
            return result;
        }
        if !window.entries.is_empty() && contains(layout.clear_button) {
            result.hit = UiHit::Clear;
            return result;
        }
    }

    if contains(layout.source_field) {
        result.hit = UiHit::SourceField;
        return result;
    }
    if contains(layout.swap_button) {
        result.hit = UiHit::SwapPaths;
        return result;
    }

    let draft_mode = window.running && window.composer_open;
    if !window.running || draft_mode {
        if !window.transfer_mode.is_delete() && contains(layout.destination_field) {
            result.hit = UiHit::DestinationField;
            return result;
        }
        if !window.transfer_mode.is_delete() && contains(layout.browse_button) {
            result.hit = UiHit::Browse;
            return result;
        }

        // Options rail: hit rects are content coordinates, so add the compact scroll offset.
        if !theme::is_empty(layout.options_rail) && contains(layout.options_rail) {
            let rail_y = dip_y + window.rail_scroll_offset;
            let mode = rail_segment_index(layout.rail_mode, 2, dip_x, rail_y);
            if mode == 0 {
                result.hit = UiHit::RailModeCopy;
                return result;
            }
            if mode == 1 {
                result.hit = UiHit::RailModeMove;
                return result;
            }
            let policy = rail_segment_index(layout.rail_policy, 3, dip_x, rail_y);
            match policy {
                0 => {
                    result.hit = UiHit::RailPolicyOverwrite;
                    return result;
                }
                1 => {
                    result.hit = UiHit::RailPolicySkip;
                    return result;
                }
                2 => {
                    result.hit = UiHit::RailPolicyRename;
                    return result;
                }
                _ => {}
            }
            for (rect, hit) in [
                (layout.rail_verify, UiHit::RailVerify),
                (layout.rail_timestamps, UiHit::RailTimestamps),
                (layout.rail_attributes, UiHit::RailAttributes),
                (layout.rail_acl, UiHit::RailAcl),
                (layout.rail_workers_minus, UiHit::RailWorkersMinus),
                (layout.rail_workers_plus, UiHit::RailWorkersPlus),
            ] {
                if theme::contains(rect, dip_x, rail_y) {
                    result.hit = hit;
                    return result;
                }
            }
        }

        // Empty-state buttons live inside the list body and exist only while the list is empty.
        let list_empty = if draft_mode {
            window.composer_draft_entries.is_empty()
        } else {
            window.entries.is_empty()
        };
        if list_empty && theme::contains(layout.empty_add_files, dip_x, dip_y) {
            result.hit = UiHit::EmptyAddFiles;
            return result;
        }
        if list_empty && theme::contains(layout.empty_add_folder, dip_x, dip_y) {
            result.hit = UiHit::EmptyAddFolder;
            return result;
        }
    }

    // Composer footer: single dynamic primary action when ready; no Pause/Cancel inside composer.
    if !window.running || draft_mode {
        let can_start = if draft_mode {
            !window.composer_draft_entries.is_empty()
                && (window.transfer_mode.is_delete()
                    || window.transfer_mode.is_verify()
                    || !trim_copy(&window.composer_draft_destination).is_empty())
        } else {
            !window.entries.is_empty()
                && (window.transfer_mode.is_delete()
                    || window.transfer_mode.is_verify()
                    || (!trim_copy(&window.destination).is_empty()
                        && !window.destination_invalid
                        && window.destination_error.is_empty()))
        };
        if can_start {
            let single_rect = if !theme::is_empty(layout.action_move) && !theme::is_empty(layout.action_copy) {
                theme::rect(
                    layout.action_copy.left,
                    layout.action_copy.top,
                    layout.action_move.right,
                    layout.action_copy.bottom,
                )
            } else {
                layout.action_copy
            };
            if contains(single_rect) {
                result.hit = UiHit::Copy;
                return result;
            }
        }
    }

    // File list rows (single tab stop; header is not clickable).
    if !theme::is_empty(layout.list_body) && theme::contains(layout.list_body, dip_x, dip_y) {
        let row = layout::list_row_from_y(layout, dip_y, window.scroll_offset);
        if row >= 0 && row < window.entries.len() as i32 {
            result.hit = UiHit::List;
            result.row = row;
        }
    }
    result
}

fn rail_segment_index(rect: D2D_RECT_F, count: i32, x: f32, y: f32) -> i32 {
    if count <= 0 || !theme::contains(rect, x, y) {
        return -1;
    }
    let inner = theme::inset(rect, theme::K_SEGMENT_INSET);
    let gap = theme::K_SEGMENT_GAP;
    let segment_width = (theme::width(inner) - gap * (count - 1) as f32) / count as f32;
    if segment_width <= 0.0 {
        return -1;
    }
    for index in 0..count {
        let left = inner.left + index as f32 * (segment_width + gap);
        if x >= left && x <= left + segment_width {
            return index;
        }
    }
    -1
}

fn focus_index(order: &[UiHit], hit: UiHit) -> i32 {
    let hit = match hit {
        UiHit::RailModeMove => UiHit::RailModeCopy,
        UiHit::RailPolicySkip | UiHit::RailPolicyRename => UiHit::RailPolicyOverwrite,
        other => other,
    };
    order
        .iter()
        .position(|candidate| *candidate == hit)
        .map(|index| index as i32)
        .unwrap_or(-1)
}

// ---------------------------------------------------------------------------------------------
// Win32 helpers (port of the C++ anonymous namespace)
// ---------------------------------------------------------------------------------------------

/// `EnumChildWindows` callback used by `repaint_settings_tree`: invalidates one child window.
unsafe extern "system" fn invalidate_child_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    // SAFETY: called by EnumChildWindows with a live child handle.
    let _ = unsafe { InvalidateRect(hwnd, None, BOOL(1)) };
    BOOL(1)
}

/// Applies the dark Win32 menu style so the `⋯` flyout matches the Fluent shell.
///
/// `SetPreferredAppMode` (ordinal 135) and `FlushMenuThemes` (ordinal 136) are undocumented
/// `uxtheme.dll` exports, so they are resolved dynamically and every failure is ignored: on a
/// Windows build without them the menus keep the system (light) appearance instead of the app
/// breaking. The app's own light theme asks for `ForceLight`, so a light window keeps light menus.
fn apply_dark_menu_mode(dark: bool) {
    type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemesFn = unsafe extern "system" fn();
    // SAFETY: uxtheme.dll is a system library and the ordinals are only called when present.
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("uxtheme.dll")) else {
            return;
        };
        if let Some(proc) = GetProcAddress(module, windows::core::PCSTR(135usize as *const u8)) {
            let set_mode: SetPreferredAppModeFn = std::mem::transmute(proc);
            // 0 = Default, 2 = ForceDark, 3 = ForceLight.
            let _ = set_mode(if dark { 2 } else { 3 });
        }
        if let Some(proc) = GetProcAddress(module, windows::core::PCSTR(136usize as *const u8)) {
            let flush_themes: FlushMenuThemesFn = std::mem::transmute(proc);
            flush_themes();
        }
    }
}

/// Queries the effective window DPI with the Win7-safe dynamic fallback chain.
pub fn query_window_dpi(hwnd: HWND) -> u32 {
    type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
    type GetDpiForMonitorFn =
        unsafe extern "system" fn(HMONITOR, i32, *mut u32, *mut u32) -> windows::core::HRESULT;
    // SAFETY: user32 is always loaded; the procedure is only called when present (Win10 1607+).
    unsafe {
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
            if let Some(proc) = GetProcAddress(user32, windows::core::s!("GetDpiForWindow")) {
                let get_dpi: GetDpiForWindowFn = std::mem::transmute(proc);
                let dpi = get_dpi(hwnd);
                if dpi != 0 {
                    return dpi;
                }
            }
        }
        if let Ok(shcore) = GetModuleHandleW(w!("shcore.dll")) {
            if let Some(proc) = GetProcAddress(shcore, windows::core::s!("GetDpiForMonitor")) {
                let get_dpi: GetDpiForMonitorFn = std::mem::transmute(proc);
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut dpi_x = 0u32;
                let mut dpi_y = 0u32;
                if get_dpi(monitor, 0, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x != 0 {
                    return dpi_x;
                }
            }
        }
        // Win7 fallback: system DPI from a display DC.
        let dc = CreateDCW(w!("DISPLAY"), PCWSTR::null(), PCWSTR::null(), None);
        if dc.is_invalid() {
            return 96;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSX);
        let _ = DeleteDC(dc);
        if dpi > 0 {
            dpi as u32
        } else {
            96
        }
    }
}

fn get_window_work_area(hwnd: HWND) -> Option<RECT> {
    // SAFETY: the monitor query has no preconditions; the struct is initialized.
    unsafe {
        let mut monitor = MONITORINFO::default();
        monitor.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        {
            Some(monitor.rcWork)
        } else {
            None
        }
    }
}

/// Sizes the window from a DIP client size before it is shown (contract 4.4: no
/// show-then-resize flash). The window is clamped to the work area.
fn fit_window_to_dip_size(hwnd: HWND, dpi: u32, dip_width: i32, dip_height: i32, center: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let mut width = (dip_width as f32 * scale).round() as i32;
    let mut height = (dip_height as f32 * scale).round() as i32;
    let work = get_window_work_area(hwnd);
    let (work_left, work_top, work_right, work_bottom) = match work {
        Some(work) => {
            width = width.min(work.right - work.left);
            height = height.min(work.bottom - work.top);
            (work.left, work.top, work.right, work.bottom)
        }
        None => (0, 0, width, height),
    };
    let mut current = RECT::default();
    // SAFETY: the window is live; RECT is an out-parameter.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut current);
    }
    let mut left = current.left;
    let mut top = current.top;
    if work.is_some() {
        if center {
            left = work_left + ((work_right - work_left) - width) / 2;
            top = work_top + ((work_bottom - work_top) - height) / 2;
        } else {
            left = left.clamp(work_left, (work_right - width).max(work_left));
            top = top.clamp(work_top, (work_bottom - height).max(work_top));
        }
    }
    // SAFETY: the window is live; the geometry is in screen pixels.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            left,
            top,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Sizes the window so the client area is the requested DIP size, clamped to the work area.
fn size_window_to_client_dip(hwnd: HWND, dpi: u32, dip_width: f32, dip_height: f32, center: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let client_width = (dip_width * scale).round().max(1.0) as i32;
    let client_height = (dip_height * scale).round().max(1.0) as i32;
    let mut window_rect = RECT {
        left: 0,
        top: 0,
        right: client_width,
        bottom: client_height,
    };
    // SAFETY: the window is live; the style queries only read.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
        let ex_style = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectEx(&mut window_rect, style, true, ex_style);
    }
    let mut width = window_rect.right - window_rect.left;
    let mut height = window_rect.bottom - window_rect.top;
    let work = get_window_work_area(hwnd);
    let (work_left, work_top, work_right, work_bottom) = match work {
        Some(work) => {
            width = width.min(work.right - work.left);
            height = height.min(work.bottom - work.top);
            (work.left, work.top, work.right, work.bottom)
        }
        None => (0, 0, width, height),
    };
    let mut current = RECT::default();
    // SAFETY: the window is live; RECT is an out-parameter.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut current);
    }
    let mut left = current.left;
    let mut top = current.top;
    if work.is_some() {
        if center {
            left = work_left + ((work_right - work_left) - width) / 2;
            top = work_top + ((work_bottom - work_top) - height) / 2;
        } else {
            left = left.clamp(work_left, (work_right - width).max(work_left));
            top = top.clamp(work_top, (work_bottom - height).max(work_top));
        }
    }
    // SAFETY: the window is live; the geometry is in screen pixels.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            left,
            top,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Minimum window size for WM_GETMINMAXINFO (contract 4.5): 560x380 DIP minimum when the work area allows
/// it, otherwise the work-area-aware minimum.
fn minimum_window_size(hwnd: HWND, dpi: u32) -> (i32, i32) {
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let mut client_width_dip = 880.0f32;
    let mut client_height_dip = 580.0f32;
    if let Some(work) = get_window_work_area(hwnd) {
        let work_width_dip = (work.right - work.left) as f32 / scale;
        let work_height_dip = (work.bottom - work.top) as f32 / scale;
        client_width_dip = client_width_dip.min(work_width_dip);
        client_height_dip = client_height_dip.min(work_height_dip);
    }
    let client_width = (client_width_dip * scale).round().max(1.0) as i32;
    let client_height = (client_height_dip * scale).round().max(1.0) as i32;
    let mut window_rect = RECT {
        left: 0,
        top: 0,
        right: client_width,
        bottom: client_height,
    };
    // SAFETY: the window is live; the style queries only read.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
        let ex_style = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectEx(&mut window_rect, style, true, ex_style);
    }
    (
        window_rect.right - window_rect.left,
        window_rect.bottom - window_rect.top,
    )
}

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        ((color.rgb >> 16) & 0xFF) | (((color.rgb >> 8) & 0xFF) << 8) | ((color.rgb & 0xFF) << 16),
    )
}

fn query_high_contrast_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    // Mirror of HIGHCONTRASTW (0x01 = HIGHCONTRASTON); declared locally because this crate build
    // does not enable the Accessibility module.
    #[repr(C)]
    struct HighContrastInfo {
        cb_size: u32,
        dw_flags: u32,
        lpsz_default_scheme: PWSTR,
    }
    let mut info = HighContrastInfo {
        cb_size: size_of::<HighContrastInfo>() as u32,
        dw_flags: 0,
        lpsz_default_scheme: PWSTR::null(),
    };
    // SAFETY: the structure is initialized with its size and lives for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size_of::<HighContrastInfo>() as u32,
            Some(&mut info as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let _: Option<BOOL> = None;
    ok.is_ok() && (info.dw_flags & 0x1) != 0
}

fn query_reduced_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut animation = BOOL(1);
    // SAFETY: the BOOL out-parameter is initialized and lives for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut animation as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && animation.0 == 0
}

fn font_family_exists(family: &str) -> bool {
    let mut log_font = LOGFONTW::default();
    log_font.lfCharSet = DEFAULT_CHARSET;
    let wide: Vec<u16> = family.encode_utf16().take(31).collect();
    for (index, unit) in wide.iter().enumerate() {
        log_font.lfFaceName[index] = *unit;
    }
    // SAFETY: GetDC(null) is the screen DC and is released below.
    let dc = unsafe { GetDC(None) };
    if dc.is_invalid() {
        return false;
    }
    unsafe extern "system" fn enum_proc(
        _: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        lparam: LPARAM,
    ) -> i32 {
        let found = lparam.0 as *mut i32;
        if !found.is_null() {
            // SAFETY: the caller passes a pointer to a live i32.
            unsafe { *found = 1 };
        }
        0
    }
    let mut found = 0i32;
    // SAFETY: the DC/LOGFONTW are live; the callback only writes to the i32 out-parameter.
    unsafe {
        EnumFontFamiliesExW(
            dc,
            &log_font,
            Some(enum_proc),
            LPARAM(&mut found as *mut i32 as isize),
            0,
        );
        ReleaseDC(None, dc);
    }
    found != 0
}

/// One-time family resolution shared by the native EDIT (contract 2.2 / 3.11).
fn ui_font_family() -> &'static str {
    static FONT_FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FONT_FAMILY.get_or_init(|| {
        if font_family_exists(theme::FONT_FAMILY_VARIABLE) {
            theme::FONT_FAMILY_VARIABLE
        } else {
            theme::FONT_FAMILY_FALLBACK
        }
    })
}

/// True when the Explorer notification area exists in this session. The tray icon is an optional
/// OS integration: in a locked-down session `Shell_NotifyIconW` cannot register, and the app must
/// keep working (DESIGN.md section 11).
fn shell_notification_area_available() -> bool {
    // SAFETY: FindWindowW has no preconditions; a null result means no shell notification area.
    let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap_or_default();
    !tray.is_invalid()
}
fn trim_copy(text: &str) -> String {
    text.trim_matches(|c| c == ' ' || c == '\t' || c == '\r' || c == '\n')
        .to_owned()
}

fn path_key(path: &str) -> String {
    path_utils::normalize_path(path, false).to_lowercase()
}


/// UI size formatting (contract examples use one decimal: "1.2 GB").
fn format_bytes_for_ui(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}


/// Leaf name of a path: the Fluent rows show the entry name, not the full path.
fn leaf_name(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn format_eta(seconds: f64) -> String {
    if !(0.0..=359999.0).contains(&seconds) {
        return String::new();
    }
    let total = seconds as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("ETA {hours}:{minutes:02}:{secs:02}")
    } else {
        format!("ETA {minutes:02}:{secs:02}")
    }
}

fn format_duration_seconds(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}







/// Pumps this thread's pending window messages while a run waits for a cross-process slot.
///
/// `WM_QUIT` is deliberately left in the queue (the peek ranges skip it) so the message loop can
/// still terminate after a close during the wait; everything else is translated/dispatched so the
/// window keeps painting and Cancel/Close are delivered.
fn pump_messages_for_instance_wait() {
    let mut message = MSG::default();
    loop {
        // SAFETY: the standard peek loop; the filter ranges exclude WM_QUIT.
        let got = unsafe {
            PeekMessageW(&mut message, None, 0, WM_QUIT - 1, PM_REMOVE).as_bool()
                || PeekMessageW(&mut message, None, WM_QUIT + 1, 0xFFFF, PM_REMOVE).as_bool()
        };
        if !got {
            break;
        }
        // SAFETY: `message` was removed from this thread's queue by PeekMessageW.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn engine_state_text(state: EngineState) -> String {
    if state == EngineState::Idle {
        return "Ready".to_owned();
    }
    StateMachineHarness::state_to_string(state).to_owned()
}

fn is_terminal_state(state: EngineState) -> bool {
    matches!(
        state,
        EngineState::Completed | EngineState::Cancelled | EngineState::Failed
    )
}

/// Largest source the self-test captures into memory. The C++ `RunSelfTest` hashes the source
/// with SHA-256 instead; no crypto crate is allowed here, so the self-test captures the bytes
/// once before the transfer (a Move deletes the source, so post-transfer reads cannot work).
const SELFTEST_CAPTURE_LIMIT_BYTES: u64 = 256 * 1024 * 1024;

/// Reads the whole source file for the self-test comparison. Failures carry a human-readable
/// reason so the single failure line names the exact problem.
fn capture_file_bytes(path: &str) -> Result<Vec<u8>, String> {
    if path.is_empty() {
        return Err("empty source path".to_owned());
    }
    if !path_utils::file_exists(path) {
        return Err(format!("source missing: {path}"));
    }
    let size = path_utils::get_file_size(path);
    if size > SELFTEST_CAPTURE_LIMIT_BYTES {
        return Err(format!(
            "source too large to capture for the self-test: {size} bytes \
             (limit {SELFTEST_CAPTURE_LIMIT_BYTES})"
        ));
    }
    std::fs::read(path).map_err(|error| format!("source unreadable: {path}: {error}"))
}

/// Prints one clear failure line naming the check that failed and marks the self-test failed.
fn fail_selftest(reason: &str, ok: &mut bool) {
    println!("selftest FAILED: {reason}");
    *ok = false;
}

/// Headless `--selftest` check for the command-line switches: every switch parses, the shell
/// verbs' combinations apply the right transfer mode/conflict policy/destination, and a missing
/// `--dest` for `--paste` is an honest error instead of a crash.
fn self_test_command_line_switches() -> bool {
    use crate::core::types::{ConflictPolicy, TransferMode};

    let mut ok = true;
    let check = |name: &str, condition: bool, ok: &mut bool| {
        if !condition {
            println!("selftest FAILED: command line: {name}");
            *ok = false;
        }
    };

    // SuperDelete: `--delete [--no-confirm-del] [--auto-close] [--tray] --sources <paths>`.
    let parsed = CommandLineOptions::parse_args([
        "--delete",
        "--no-confirm-del",
        "--auto-close",
        "--tray",
        "--sources",
        "C:\\selftest\\a.txt",
        "C:\\selftest\\b.txt",
    ]);
    check("--delete parses", parsed.delete_requested, &mut ok);
    check("--no-confirm-del parses", parsed.no_confirm_del, &mut ok);
    check("--auto-close parses", parsed.auto_close, &mut ok);
    check("--tray parses", parsed.run_in_tray, &mut ok);
    check(
        "--sources consumes every following path",
        parsed.sources == vec!["C:\\selftest\\a.txt", "C:\\selftest\\b.txt"],
        &mut ok,
    );
    let mut probe = MainWindow::new();
    check(
        "SuperDelete options apply",
        probe.apply_command_line_options(&parsed).is_ok(),
        &mut ok,
    );
    check(
        "--delete enters Delete mode (never a silent Copy)",
        probe.transfer_mode_for_test() == TransferMode::DeleteAll,
        &mut ok,
    );
    let (auto_close, tray_start, no_confirm_del) = probe.cli_switches_for_test();
    check("--auto-close applies", auto_close, &mut ok);
    check("--tray applies", tray_start, &mut ok);
    check("--no-confirm-del applies with --delete", no_confirm_del, &mut ok);

    // SuperMove with no overwrite: Move mode + Skip conflict policy.
    let parsed = CommandLineOptions::parse_args([
        "--move-no-overwrite",
        "--sources",
        "C:\\selftest\\c.txt",
    ]);
    check(
        "--move-no-overwrite requests a Move",
        parsed.move_requested && parsed.move_no_overwrite,
        &mut ok,
    );
    let mut probe = MainWindow::new();
    check(
        "--move-no-overwrite options apply",
        probe.apply_command_line_options(&parsed).is_ok(),
        &mut ok,
    );
    check(
        "--move-no-overwrite applies no-overwrite",
        probe.transfer_mode_for_test() == TransferMode::MoveNoOverwrite
            && probe.conflict_policy_for_test() == ConflictPolicy::Skip,
        &mut ok,
    );

    // SuperPaste: `--paste --dest <folder>`.
    let parsed = CommandLineOptions::parse_args(["--paste", "--dest", "C:\\selftest\\dest"]);
    check("--paste parses", parsed.paste_requested, &mut ok);
    check(
        "--dest parses",
        parsed.destination == "C:\\selftest\\dest",
        &mut ok,
    );
    let mut probe = MainWindow::new();
    check(
        "--paste with --dest applies",
        probe.apply_command_line_options(&parsed).is_ok()
            && probe.destination_for_test() == "C:\\selftest\\dest",
        &mut ok,
    );

    // `--paste` without a destination is an honest error, not a crash or a silent Copy.
    let parsed = CommandLineOptions::parse_args(["--paste"]);
    let mut probe = MainWindow::new();
    check(
        "--paste without --dest is an honest error",
        matches!(probe.apply_command_line_options(&parsed), Err(ref message) if !message.is_empty()),
        &mut ok,
    );

    // Integration page → Copy verb: `--copy-mode <label> --no-confirm`.
    let parsed = CommandLineOptions::parse_args([
        "--copy-mode",
        "Diff (No overwrite)",
        "--no-confirm",
        "--sources",
        "C:\\selftest\\copy.txt",
    ]);
    check(
        "--copy-mode parses",
        parsed.copy_mode == "Diff (No overwrite)",
        &mut ok,
    );
    check("--no-confirm parses", parsed.no_confirm, &mut ok);
    let mut probe = MainWindow::new();
    check(
        "--copy-mode options apply",
        probe.apply_command_line_options(&parsed).is_ok(),
        &mut ok,
    );
    check(
        "--copy-mode selects the mode",
        probe.transfer_mode_for_test() == TransferMode::DiffNoOverwrite,
        &mut ok,
    );
    let (no_confirm, confirm_every_time) = probe.cli_shell_confirm_switches_for_test();
    check(
        "--no-confirm applies",
        no_confirm && !confirm_every_time,
        &mut ok,
    );

    // Integration page → "Confirm every time": `--confirm` (and `--copy-mode=` inline form).
    let parsed = CommandLineOptions::parse_args([
        "--confirm",
        "--copy-mode=Diff (Newer)",
        "--sources",
        "C:\\selftest\\move.txt",
    ]);
    check(
        "--copy-mode= parses",
        parsed.copy_mode == "Diff (Newer)",
        &mut ok,
    );
    let mut probe = MainWindow::new();
    check(
        "--confirm options apply",
        probe.apply_command_line_options(&parsed).is_ok(),
        &mut ok,
    );
    let (no_confirm, confirm_every_time) = probe.cli_shell_confirm_switches_for_test();
    check(
        "--confirm applies",
        confirm_every_time && !no_confirm,
        &mut ok,
    );

    // A destructive/stale shell copy mode is refused instead of making the Copy verb dangerous.
    let parsed = CommandLineOptions::parse_args(["--copy-mode", "Delete all"]);
    let mut probe = MainWindow::new();
    check(
        "--copy-mode refuses a destructive mode",
        probe.apply_command_line_options(&parsed).is_err()
            && probe.transfer_mode_for_test() != TransferMode::DeleteAll,
        &mut ok,
    );

    // Unknown/malformed arguments stay ignored; a dangling `--dest` must not swallow an option.
    let parsed = CommandLineOptions::parse_args(["--bogus", "--dest", "--tray", "--source"]);
    check(
        "unknown/malformed arguments are ignored",
        parsed.destination.is_empty() && parsed.run_in_tray && parsed.sources.is_empty(),
        &mut ok,
    );

    // `--selftest`, `--install` and `/job=` keep parsing.
    let parsed = CommandLineOptions::parse_args(["--selftest", "--install", "/job=nightly"]);
    check(
        "maintenance flags keep parsing",
        parsed.self_test && parsed.install_app && parsed.job_name == "nightly",
        &mut ok,
    );

    ok
}


// Keyboard constants (used as plain values; the crate exports VIRTUAL_KEY newtypes).
const VK_TAB_VALUE: u32 = 0x09;
const VK_RETURN_VALUE: u32 = 0x0D;
const VK_ESCAPE_VALUE: u32 = 0x1B;
const VK_SPACE_VALUE: u32 = 0x20;
const VK_PRIOR_VALUE: u32 = 0x21;
const VK_NEXT_VALUE: u32 = 0x22;
const VK_END_VALUE: u32 = 0x23;
const VK_HOME_VALUE: u32 = 0x24;
const VK_LEFT_VALUE: u32 = 0x25;
const VK_UP_VALUE: u32 = 0x26;
const VK_RIGHT_VALUE: u32 = 0x27;
const VK_DOWN_VALUE: u32 = 0x28;
const VK_DELETE_VALUE: u32 = 0x2E;
const VK_OEM_COMMA_VALUE: u32 = 0xBC;
const VK_OEM_3_VALUE: u32 = 0xC0;

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let window_ptr = ref_data as *mut MainWindow;
    if !window_ptr.is_null() {
        // SAFETY: `ref_data` is the live MainWindow pointer passed to SetWindowSubclass.
        let window = unsafe { &mut *window_ptr };
        match message {
            WM_KEYDOWN => {
                if window.on_edit_key_down(wparam.0 as u32) {
                    return LRESULT(0);
                }
            }
            WM_DROPFILES => {
                // A drop on the destination field fills the destination (contract 3.4); the main
                // window keeps its existing drop behaviour (add sources).
                window.on_edit_drop(HDROP(wparam.0 as *mut core::ffi::c_void));
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                window.focused = UiHit::DestinationField;
                window.focus_visible = true;
                window.invalidate();
            }
            WM_LBUTTONDBLCLK => {
                window.browse_destination();
                return LRESULT(0);
            }
            WM_SETFOCUS => window.on_edit_focus_changed(true),
            WM_KILLFOCUS => window.on_edit_focus_changed(false),
            _ => {}
        }
    }
    // SAFETY: forwards to the default EDIT procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Subclass procedure of the search box's native EDIT.
///
/// The text is mirrored into `MainWindow::search_query` so the drawing, the accessibility snapshot
/// and the queue filtering all see exactly what the user typed.
unsafe extern "system" fn search_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let window_ptr = ref_data as *mut MainWindow;
    if !window_ptr.is_null() {
        // SAFETY: `ref_data` is the live MainWindow pointer passed to SetWindowSubclass.
        let window = unsafe { &mut *window_ptr };
        match message {
            WM_KEYUP | WM_CHAR | WM_PASTE | WM_CUT | WM_CLEAR => {
                window.sync_search_from_edit();
            }
            WM_KEYDOWN => {
                let key = wparam.0 as u32;
                if key == VK_ESCAPE_VALUE {
                    window.clear_search();
                    if !window.hwnd.is_invalid() {
                        unsafe {
                            let _ = SetFocus(window.hwnd);
                        }
                    }
                    window.invalidate();
                    return LRESULT(0);
                }
                if key == VK_DOWN_VALUE && !window.search_hits.is_empty() {
                    let count = window.search_hits.len() as i32;
                    window.search_selected = (window.search_selected + 1).rem_euclid(count);
                    window.invalidate();
                    return LRESULT(0);
                }
                if key == VK_UP_VALUE && !window.search_hits.is_empty() {
                    let count = window.search_hits.len() as i32;
                    window.search_selected = (window.search_selected - 1).rem_euclid(count);
                    window.invalidate();
                    return LRESULT(0);
                }
                if key == VK_RETURN_VALUE && !window.search_hits.is_empty() {
                    let idx = window.search_selected.max(0) as usize;
                    window.execute_search_hit(idx);
                    return LRESULT(0);
                }
                if key == VK_TAB_VALUE {
                    // SAFETY: GetKeyState has no preconditions.
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    window.move_focus(!shift);
                    return LRESULT(0);
                }
            }
            WM_SETFOCUS => {
                window.focused = UiHit::SearchBox;
                window.invalidate();
            }
            WM_KILLFOCUS => {
                if window.focused == UiHit::SearchBox {
                    window.focused = UiHit::None;
                    window.focus_visible = false;
                    window.invalidate();
                }
            }
            WM_LBUTTONDOWN => {
                window.focused = UiHit::SearchBox;
                window.focus_visible = false;
                window.invalidate();
            }
            _ => {}
        }
    }
    // SAFETY: forwards to the default EDIT procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn path_edit_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let window_ptr = ref_data as *mut MainWindow;
    if !window_ptr.is_null() {
        let window = unsafe { &mut *window_ptr };
        match message {
            WM_CHAR => {
                if wparam.0 == 0x0D || wparam.0 == 0x1B {
                    return LRESULT(0);
                }
            }
            WM_KEYDOWN => {
                let key = wparam.0 as u32;
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                if ctrl && key == 'F' as u32 {
                    let p = window.active_browser_pane();
                    window.cancel_browser_path_edit();
                    window.open_browser_filter(p);
                    return LRESULT(0);
                }
                if key == VK_RETURN_VALUE {
                    window.commit_browser_path_edit();
                    return LRESULT(0);
                }
                if key == VK_ESCAPE_VALUE {
                    window.cancel_browser_path_edit();
                    return LRESULT(0);
                }
                if key == VK_TAB_VALUE {
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    window.cancel_browser_path_edit();
                    window.move_focus(!shift);
                    return LRESULT(0);
                }
            }
            WM_KILLFOCUS => {
                window.cancel_browser_path_edit();
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn filter_edit_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let window_ptr = ref_data as *mut MainWindow;
    if !window_ptr.is_null() {
        let window = unsafe { &mut *window_ptr };
        match message {
            WM_CHAR => {
                if wparam.0 == 0x0D || wparam.0 == 0x1B {
                    return LRESULT(0);
                }
            }
            WM_KEYDOWN => {
                let key = wparam.0 as u32;
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
                if ctrl && key == 'L' as u32 {
                    let p = window.active_browser_pane();
                    window.begin_browser_path_edit(p);
                    return LRESULT(0);
                }
                if key == VK_ESCAPE_VALUE {
                    let p = window.active_browser_pane();
                    window.close_browser_filter(p);
                    return LRESULT(0);
                }
                if key == VK_RETURN_VALUE {
                    if !window.hwnd.is_invalid() {
                        unsafe {
                            let _ = SetFocus(window.hwnd);
                        }
                    }
                    return LRESULT(0);
                }
                if key == VK_TAB_VALUE {
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                    window.move_focus(!shift);
                    return LRESULT(0);
                }
            }
            WM_KEYUP | WM_PASTE | WM_CUT | WM_CLEAR => {
                let res = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
                window.sync_browser_filter_from_edit();
                return res;
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------------------------
// Process entry point
// ---------------------------------------------------------------------------------------------
/// Process entry point: creates the window, applies command-line preload/self-test behavior and
/// returns the exit code. COM/Common-Controls initialization happens in `main.rs`, exactly like
/// `src/main.cpp`.
///
/// Port of the body of `wWinMain` in `src/main.cpp`.
fn history_storage_path() -> std::path::PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = std::path::PathBuf::from(appdata).join("SuperCopy");
        let _ = std::fs::create_dir_all(&dir);
        dir.join("history.json")
    } else {
        std::path::PathBuf::from("history.json")
    }
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn save_history_rows(rows: &[FluentHistoryRow]) {
    let mut out = String::from("[\n");
    for (idx, row) in rows.iter().take(100).enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str("  {\"name\":");
        out.push_str(&json_escape_str(&row.name));
        out.push_str(",\"detail\":");
        out.push_str(&json_escape_str(&row.detail));
        out.push_str(",\"size_text\":");
        out.push_str(&json_escape_str(&row.size_text));
        out.push_str(",\"status\":");
        out.push_str(&json_escape_str(&row.status));
        out.push_str(",\"verified\":");
        out.push_str(if row.verified { "true" } else { "false" });
        out.push_str(",\"target_path\":");
        out.push_str(&json_escape_str(&row.target_path));
        out.push('}');
    }
    out.push_str("\n]\n");
    let _ = std::fs::write(history_storage_path(), out);
}

fn extract_json_str_field(obj: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let Some(start) = obj.find(&needle) else {
        return String::new();
    };
    let rest = &obj[start + needle.len()..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => break,
            }
        } else if ch == '"' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

fn load_history_rows() -> Vec<FluentHistoryRow> {
    let Ok(raw) = std::fs::read_to_string(history_storage_path()) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if !t.starts_with('{') {
            continue;
        }
        let name = extract_json_str_field(t, "name");
        if name.is_empty() {
            continue;
        }
        rows.push(FluentHistoryRow {
            name,
            detail: extract_json_str_field(t, "detail"),
            size_text: extract_json_str_field(t, "size_text"),
            status: extract_json_str_field(t, "status"),
            verified: t.contains("\"verified\":true"),
            target_path: extract_json_str_field(t, "target_path"),
        });
        if rows.len() >= 100 {
            break;
        }
    }
    rows
}

fn lan_manual_ip_edit_visible(
    startup_preparing: bool,
    composer_open: bool,
    modal_open: bool,
    onboarding_open: bool,
    sidebar_tab: u8,
    lan_peer_drop_page_open: bool,
    p2p_live: bool,
) -> bool {
    !startup_preparing
        && !composer_open
        && !modal_open
        && !onboarding_open
        && sidebar_tab == TAB_LAN_TRANSFER
        && !(lan_peer_drop_page_open && p2p_live)
}

fn register_supercopy_jump_list() {
    use crate::ui::i18n::tf;
    let tasks = vec![
        (tf("jumplist.new_transfer").to_owned(), "--tab transfers".to_owned()),
        (tf("jumplist.lan_transfer").to_owned(), "--tab lan".to_owned()),
        (tf("jumplist.remote_sites").to_owned(), "--tab sites".to_owned()),
        (tf("jumplist.history").to_owned(), "--tab history".to_owned()),
        (tf("jumplist.settings").to_owned(), "--tab settings".to_owned()),
    ];
    crate::platform::jumplist::register_jump_list_async(tasks);
}

pub fn run(options: CommandLineOptions) -> i32 {
    // Release the thread-local D2D/DirectWrite control cache before Rust's TLS destructors run:
    // releasing it during process teardown faults inside DXGI after any owner-drawn control was
    // painted (see `dark_controls::release_thread_d2d_state`).
    let _d2d_state_guard = crate::ui::dark_controls::ThreadD2dStateGuard;
    // CLI `--enqueue`: if SuperCopy is already running, forward the batch via bounded
    // `SendMessageTimeoutW` (1.5 s + SMTO_ABORTIFHUNG) so a hung instance never freezes the new one.
    if options.enqueue_if_busy
        && !options.self_test
        && options.job_name.trim().is_empty()
        && !options.sources.is_empty()
    {
        let class_w = to_wide(CLASS_NAME);
        if let Ok(existing) = unsafe { FindWindowW(PCWSTR::from_raw(class_w.as_ptr()), None) } {
            if !existing.is_invalid() {
                let mut payload = String::new();
                payload.push_str(if options.move_requested { "MOVE\n" } else { "COPY\n" });
                payload.push_str(options.destination.trim());
                payload.push('\n');
                for src in &options.sources {
                    payload.push_str(src.trim());
                    payload.push('\n');
                }
                let mut cds = COPYDATASTRUCT {
                    dwData: COPYDATA_ENQUEUE_BATCH,
                    cbData: payload.len() as u32,
                    lpData: payload.as_ptr() as *mut core::ffi::c_void,
                };
                let mut result_val: usize = 0;
                let delivered = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
                        existing,
                        WM_COPYDATA,
                        WPARAM(0),
                        LPARAM(&mut cds as *mut COPYDATASTRUCT as isize),
                        windows::Win32::UI::WindowsAndMessaging::SMTO_ABORTIFHUNG
                            | windows::Win32::UI::WindowsAndMessaging::SMTO_NORMAL,
                        1500,
                        Some(&mut result_val),
                    )
                };
                if delivered.0 != 0 {
                    return 0;
                }
            }
        }
    }

    // Taskbar Jump List single-instance routing: if SuperCopy is already running and the user
    // clicked a Jump List task (`--tab <name>`), focus the running window on that tab and exit.
    // Skip handoff when launching an elevated instance or targeting a specific Settings page
    // (e.g., UAC relaunch onto Settings -> Integration) so it never routes back to a closing non-admin window.
    if let Some(tab) = options.initial_tab {
        if !options.self_test
            && options.job_name.trim().is_empty()
            && options.sources.is_empty()
            && options.initial_settings_page.is_none()
            && !crate::platform::security::is_process_elevated()
        {
            let class_w = to_wide(CLASS_NAME);
            if let Ok(existing) = unsafe { FindWindowW(PCWSTR::from_raw(class_w.as_ptr()), None) } {
                if !existing.is_invalid() {
                    let _ = unsafe {
                        PostMessageW(existing, MSG_ACTIVATE_TAB, WPARAM(tab as usize), LPARAM(0))
                    };
                    return 0;
                }
            }
        }
    }

    // SAFETY: GetModuleHandleW(None) returns the module handle of the running executable.
    let module = unsafe { GetModuleHandleW(None) };
    let instance = HINSTANCE(
        module
            .map(|module| module.0)
            .unwrap_or(std::ptr::null_mut()),
    );

    // Boxed so the window-procedure context address is stable for the lifetime of the window.
    let mut window = Box::new(MainWindow::new());
    // `/job=<name>` is the Task Scheduler entry point: run headless, never show a window, dialog or
    // notification, and return 0 only when the run completed with no failures.
    let unattended = !options.job_name.trim().is_empty();
    window.set_unattended_mode(unattended);
    if !unattended {
        // The transfer engine runs SFTP on worker threads: give it a prompt bridge that posts to
        // this window. Headless `/job=` runs deliberately get no bridge, so an unknown host key
        // fails with an actionable error instead of hanging on a dialog nobody can see.
        crate::core::remote::ssh::set_host_key_prompter_factory(|| {
            Box::new(crate::ui::host_key::WindowHostKeyPrompter::new())
        });
    }
    // `--tray` starts minimized to the notification area: create the window hidden and add the
    // tray icon in `on_create`, then hide (or fall back to showing) it below.
    let show_command = if options.run_in_tray || unattended {
        SW_HIDE.0 as i32
    } else {
        SW_SHOWNORMAL.0 as i32
    };
    if !window.create(instance, show_command) {
        window.shutdown();
        return 1;
    }

    // Apply the switches that used to be parsed and forgotten before any preload starts a run.
    if let Err(error) = window.apply_command_line_options(&options) {
        window.report_launch_error(&error);
    }
    if options.run_in_tray && !unattended {
        window.start_in_tray();
    }

    if unattended {
        let loaded = crate::platform::jobs::load_jobs();
        let job = loaded
            .into_iter()
            .find(|job| job.name == options.job_name);
        let Some(job) = job else {
            let message = format!(
                "Scheduled job '{}' was not found in jobs.json.",
                options.job_name
            );
            crate::platform::console::log_event("JOB", &message);
            let _ = crate::platform::jobs::append_job_log(
                &options.job_name,
                &format!("exit=1 {message}"),
            );
            window.shutdown();
            return 1;
        };
        if let Err(error) = window.apply_job_definition(&job) {
            crate::platform::console::log_event("JOB", &error);
            let _ = crate::platform::jobs::append_job_log(
                &options.job_name,
                &format!("exit=1 {error}"),
            );
            window.shutdown();
            return 1;
        }
        // A job whose sources cannot be added to the list (offline daemon, unplugged drive,
        // renamed folder) must fail here and now. `preload_from_command_line` only posts the
        // auto-start message when it added at least one entry, so without this check the hidden
        // unattended window would sit in the message loop forever with no user to press Start
        // (F1, t13/t22).
        if window.entries.is_empty() && !window.unattended_finished {
            window.finish_unattended(1, "state=failed reason=the job has no source items");
        }
    } else if !options.sources.is_empty() {
        window.preload_from_command_line(&options.sources, options.move_requested);
    }
    if options.paste_requested && !unattended {
        // `apply_command_line_options` already rejected `--paste` without `--dest` honestly.
        if !options.destination.trim().is_empty() {
            if let Err(error) = window.preload_from_clipboard() {
                window.report_launch_error(&error);
            }
        }
    }
    if !options.self_test && !unattended {
        register_supercopy_jump_list();
    }
    if options.open_settings && !options.self_test && !unattended {
        // SAFETY: the window exists and the message is a documented app-private message.
        let _ = unsafe { PostMessageW(window.hwnd(), MSG_OPEN_SETTINGS, WPARAM(0), LPARAM(0)) };
    } else if let Some(tab) = options.initial_tab {
        if !options.self_test && !unattended {
            if tab == TAB_SETTINGS {
                if let Some(page) = options.initial_settings_page {
                    window.d2d_settings.switch_page(page, true);
                }
            }
            let _ = unsafe {
                PostMessageW(window.hwnd(), MSG_ACTIVATE_TAB, WPARAM(tab as usize), LPARAM(0))
            };
        }
    }

    let mut exit_code;
    if options.self_test {
        if options.inject_render_failure {
            window.set_self_test_render_failure(true);
        }
        let copy_source = (!options.copy_source.is_empty()).then_some(options.copy_source.as_str());
        let copy_destination =
            (!options.copy_destination.is_empty()).then_some(options.copy_destination.as_str());
        exit_code = if window.run_self_test(copy_source, copy_destination) {
            0
        } else {
            1
        };
    } else {
        exit_code = window.run_message_loop();
    }

    window.shutdown();
    // N5: fold any shutdown/renderer/UI failure into the process exit code even if the message
    // loop itself returned 0.
    if exit_code == 0 && window.shutdown_failure() {
        exit_code = 1;
    }
    exit_code
}

pub fn is_system_dark_mode() -> bool {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    let subkey = crate::core::path_utils::to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val_name = crate::core::path_utils::to_wide("AppsUseLightTheme");
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR::from_raw(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let mut val: u32 = 1;
            let mut val_type = REG_DWORD;
            let mut val_size = core::mem::size_of::<u32>() as u32;
            let res = RegQueryValueExW(
                hkey,
                windows::core::PCWSTR::from_raw(val_name.as_ptr()),
                None,
                Some(&mut val_type),
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut val_size),
            );
            let _ = RegCloseKey(hkey);
            if res.is_ok() && val == 0 {
                return true;
            }
        }
    }
    false
}

pub fn update_maximized_dwm_chrome(hwnd: HWND, maximized: bool) {
    if hwnd.is_invalid() {
        return;
    }
    // DWMWA_WINDOW_CORNER_PREFERENCE = 33 (1 = DONOTROUND, 2 = ROUND)
    let corner_pref: u32 = if maximized { 1 } else { 2 };
    // DWMWA_BORDER_COLOR = 34 (0xFFFFFFFE = DWMWA_COLOR_NONE, 0xFFFFFFFF = DWMWA_COLOR_DEFAULT)
    let border_color: u32 = if maximized { 0xFFFF_FFFE } else { 0xFFFF_FFFF };
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(33),
            &corner_pref as *const _ as *const core::ffi::c_void,
            core::mem::size_of::<u32>() as u32,
        );
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(34),
            &border_color as *const _ as *const core::ffi::c_void,
            core::mem::size_of::<u32>() as u32,
        );
    }
}

pub fn update_window_dark_mode(hwnd: HWND, dark: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let use_dark: i32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(20),
            &use_dark as *const _ as *const core::ffi::c_void,
            core::mem::size_of::<i32>() as u32,
        );
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(19),
            &use_dark as *const _ as *const core::ffi::c_void,
            core::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn copy_text_to_clipboard(hwnd: HWND, text: &str) {
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
    let wide = to_wide(text);
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(hwnd).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(h_mem) = GlobalAlloc(GHND, byte_len) {
                let ptr = GlobalLock(h_mem);
                let mut handed_to_clipboard = false;
                if !ptr.is_null() {
                    core::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
                    let _ = GlobalUnlock(h_mem);
                    handed_to_clipboard = SetClipboardData(
                        13, /* CF_UNICODETEXT */
                        windows::Win32::Foundation::HANDLE(h_mem.0),
                    )
                    .is_ok();
                }
                if !handed_to_clipboard {
                    let _ = GlobalFree(h_mem);
                }
            }
            let _ = CloseClipboard();
        }
    }
}

pub fn read_text_from_clipboard(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        if IsClipboardFormatAvailable(13).is_ok() && OpenClipboard(hwnd).is_ok() {
            let handle = GetClipboardData(13);
            let mut text = None;
            if let Ok(handle) = handle {
                let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0));
                if !ptr.is_null() {
                    let pw = PCWSTR::from_raw(ptr as *const u16);
                    if let Ok(s) = pw.to_string() {
                        text = Some(s);
                    }
                    let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(handle.0));
                }
            }
            let _ = CloseClipboard();
            return text;
        }
    }
    None
}

/// `CF_HDROP` — the Explorer file-list clipboard format. The `windows` crate declares the
/// constant under `Win32::System::Ole` (feature not enabled by this build), so the stable
/// Win32 value is used directly, the same way this file uses `CF_UNICODETEXT` (13).
const CF_HDROP_FORMAT: u32 = 15;

/// Reads the `CF_HDROP` file list from the clipboard (the payload Explorer's Copy places there).
///
/// Returns an honest error when the clipboard holds no file list, cannot be opened, or its data
/// cannot be read; the handle itself stays owned by the clipboard and is never freed here.
pub fn clipboard_file_list(hwnd: HWND) -> Result<Vec<String>, String> {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };

    // SAFETY: every call follows the clipboard contract: open, read while open, close; the
    // returned handle is borrowed (the clipboard owns it) and is not freed.
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP_FORMAT).is_err() {
            return Err(
                "The clipboard does not contain files. Copy files in Explorer first.".to_owned(),
            );
        }
        OpenClipboard(hwnd).map_err(|error| format!("Cannot open the clipboard: {error}"))?;

        let result = (|| -> Result<Vec<String>, String> {
            let handle = GetClipboardData(CF_HDROP_FORMAT)
                .map_err(|error| format!("Cannot read the clipboard file list: {error}"))?;
            let drop = HDROP(handle.0);
            let count = DragQueryFileW(drop, 0xFFFF_FFFF, None);
            if count == 0 {
                return Err("The clipboard file list is empty.".to_owned());
            }
            let mut paths = Vec::with_capacity(count as usize);
            for index in 0..count {
                let length = DragQueryFileW(drop, index, None);
                if length == 0 {
                    continue;
                }
                let mut buffer = vec![0u16; length as usize + 1];
                let written = DragQueryFileW(drop, index, Some(&mut buffer));
                if written == 0 {
                    continue;
                }
                let path = String::from_utf16_lossy(&buffer[..written as usize]);
                if !path.is_empty() {
                    paths.push(path);
                }
            }
            Ok(paths)
        })();

        let _ = CloseClipboard();
        result
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod phase2_workflow_tests;
