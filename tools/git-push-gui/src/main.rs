#![windows_subsystem = "windows"]

mod config;
mod git;
mod i18n;
mod setup;
mod ui;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, InvalidateRect, SetBkColor, SetTextColor,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY, FF_DONTCARE, HBRUSH,
    HDC, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, LoadCursorW, LoadIconW, MessageBoxW, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_OWNERDRAW,
    CBN_SELCHANGE, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBS_DROPDOWN,
    CBS_DROPDOWNLIST, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_PASSWORD, ES_READONLY, GWLP_USERDATA, HMENU, ICON_BIG, ICON_SMALL, IDC_ARROW, IDYES,
    LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_GETCURSEL,
    LB_GETITEMRECT, LB_ITEMFROMPOINT, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT,
    MB_ICONWARNING, MB_YESNO, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_LBUTTONDOWN, WM_RBUTTONUP,
    WM_SETFONT, WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_EX_WINDOWEDGE,
    WS_HSCROLL, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use config::AppConfig;
use git::actions::{poll_latest_ci_status, query_workflow_runs_text, CiPollState};
use git::auth;
use git::gitignore::{
    append_to_gitignore, check_and_untrack_cached, human_size, scan_repo_tree, template_body,
    to_gitignore_pattern, RepoTreeItem,
};
use git::remote_check::{
    check_remote_health, create_github_repo, parse_github_owner_repo, upsert_remote_url,
    RepoHealthState,
};
use git::status::{query_status, FileEntry, ParsedStatus};
use git::{discard_file, get_file_diff, git_toplevel, link_and_first_push, run_git, stage_file, unstage_file};
use i18n::{I18n, Language};
use setup::env_installer::{
    check_git_environment, install_git_and_lfs, track_large_files_with_lfs, GitEnvStatus,
    InstallStage,
};
use ui::diff_viewer::{draw_diff_line, open_popout_diff_window, parse_diff, DiffLine};
use ui::source_control::{
    build_source_rows, draw_source_row, hit_test_row_click, show_context_menu, ContextMenuAction,
    RowClickAction, SourceRow,
};
use ui::{
    copy_to_clipboard, draw_fluent_owner_button, enable_dark_titlebar, get_text, set_text, to_wide,
    BtnStyle, COL_BG, COL_SURFACE, COL_TEXT,
};

const WM_UI_EVENT: u32 = WM_APP + 10;
const WM_SC_ROW_CLICK: u32 = WM_APP + 11;
const WM_SC_ROW_RCLICK: u32 = WM_APP + 12;
const TIMER_ACTIONS_POLL: usize = 101;

// Control IDs
const ID_TAB_PUSH: i32 = 1001;
const ID_TAB_ACTIONS: i32 = 1002;
const ID_TAB_DASH: i32 = 1003;
const ID_TAB_IGNORE: i32 = 1004;
const ID_LANG_COMBO: i32 = 1005;

const ID_REPO_COMBO: i32 = 1010;
const ID_BTN_BROWSE: i32 = 1011;
const ID_BTN_REFRESH: i32 = 1012;

const ID_REMOTE_EDIT_BOX: i32 = 1020;
const ID_BTN_REMOTE_EDIT: i32 = 1021;
const ID_BTN_REMOTE_COPY: i32 = 1022;
const ID_BTN_REMOTE_SAVE: i32 = 1023;
const ID_BTN_REMOTE_SAVEPUSH: i32 = 1024;
const ID_BTN_REMOTE_CANCEL: i32 = 1025;
const ID_CHK_PRIVATE: i32 = 1026;
const ID_BTN_HEALTH_FIX: i32 = 1027;
const ID_BTN_HEALTH_FIX2: i32 = 1028;

const ID_BTN_ENV_INSTALL: i32 = 1030;
const ID_BTN_LFS_TRACK: i32 = 1031;

const ID_BRANCH_COMBO: i32 = 1040;
const ID_BTN_BRANCH_SWITCH: i32 = 1041;
const ID_SC_LIST: i32 = 1042;
const ID_DIFF_LIST: i32 = 1043;
const ID_BTN_DIFF_POPOUT: i32 = 1044;
const ID_COMMIT_EDIT: i32 = 1045;
const ID_TAG_EDIT: i32 = 1046;
const ID_CHK_PUSH_TAG: i32 = 1047;
const ID_CHK_AUTO_IGN: i32 = 1048;
const ID_BTN_SMART_SYNC: i32 = 1050;
const ID_BTN_PULL: i32 = 1051;
const ID_BTN_FETCH: i32 = 1052;
const ID_BTN_STASH: i32 = 1053;
const ID_BTN_STASH_POP: i32 = 1054;
const ID_BTN_UNDO: i32 = 1055;
const ID_BTN_FORCE_PUSH: i32 = 1056;
const ID_BTN_OPEN_IGN: i32 = 1057;
const ID_LOG_EDIT: i32 = 1058;

const ID_ACT_TOKEN_EDIT: i32 = 1060;
const ID_ACT_SAVE_PAT: i32 = 1061;
const ID_ACT_CLEAR_PAT: i32 = 1062;
const ID_ACT_REFRESH: i32 = 1063;
const ID_ACT_OPEN_WEB: i32 = 1064;
const ID_ACT_AUTO_POLL: i32 = 1065;
const ID_ACT_OUTPUT: i32 = 1066;

const ID_DASH_SCAN: i32 = 1070;
const ID_DASH_FETCH_ALL: i32 = 1071;
const ID_DASH_OUTPUT: i32 = 1072;

const ID_IGN_BROWSE_FILES: i32 = 1080;
const ID_IGN_BROWSE_FOLDER: i32 = 1081;
const ID_IGN_REFRESH_TREE: i32 = 1082;
const ID_IGN_SHOW_IGNORED: i32 = 1083;
const ID_IGN_TREE_LIST: i32 = 1084;
const ID_IGN_ADD_PATH: i32 = 1085;
const ID_IGN_ADD_EXT: i32 = 1086;
const ID_IGN_TPL_BASE: i32 = 1090; // 1090..1095
const ID_IGN_EDITOR: i32 = 1096;
const ID_IGN_SAVE: i32 = 1097;
const ID_IGN_UNTRACK: i32 = 1098;
const ID_IGN_RELOAD: i32 = 1099;

#[derive(Debug)]
enum UiEvent {
    EnvChecked(GitEnvStatus),
    InstallProgress(InstallStage),
    InstallFinished(Result<GitEnvStatus, String>),
    RepoRefreshed(RepoSnapshot),
    DiffLoaded {
        title: String,
        lines: Vec<DiffLine>,
    },
    LogLine(String),
    OpFinished {
        refresh_repo: bool,
        start_ci_poll: bool,
        message: String,
    },
    CiUpdated(CiPollState),
    ActionsLoaded(String),
    DashboardLoaded(String),
    TreeLoaded(Vec<RepoTreeItem>),
    GitIgnoreLoaded(String),
}

#[derive(Debug, Clone)]
struct RepoSnapshot {
    root: PathBuf,
    branch: String,
    branches: Vec<String>,
    ahead: usize,
    behind: usize,
    stash_count: usize,
    parsed: ParsedStatus,
    health: RepoHealthState,
    owner_repo: Option<String>,
}

struct AppState {
    hwnd: HWND,
    dpi: u32,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    cfg: AppConfig,
    i18n: I18n,
    active_tab: usize,
    busy: bool,

    // Runtime state
    env_status: GitEnvStatus,
    env_banner_msg: String,
    current_root: PathBuf,
    current_branch: String,
    ahead: usize,
    behind: usize,
    stash_count: usize,
    health: RepoHealthState,
    owner_repo: Option<String>,
    remote_edit_mode: bool,
    ci_state: CiPollState,

    // Source control & diff
    parsed_status: ParsedStatus,
    staged_expanded: bool,
    unstaged_expanded: bool,
    source_rows: Vec<SourceRow>,
    diff_title: String,
    diff_lines: Vec<DiffLine>,

    // Gitignore tree
    tree_items: Vec<RepoTreeItem>,

    // GDI resources
    font_ui: HFONT,
    font_bold: HFONT,
    font_mono: HFONT,
    br_bg: HBRUSH,
    br_surface: HBRUSH,

    // Controls — Header & Shared
    tab_btns: [HWND; 4],
    lang_combo: HWND,
    lbl_repo: HWND,
    repo_combo: HWND,
    btn_browse: HWND,
    btn_refresh: HWND,

    // Remote bar
    lbl_remote: HWND,
    lbl_remote_view: HWND,
    remote_edit_box: HWND,
    btn_remote_edit: HWND,
    btn_remote_copy: HWND,
    btn_remote_save: HWND,
    btn_remote_savepush: HWND,
    btn_remote_cancel: HWND,
    chk_private: HWND,
    btn_health_fix: HWND,
    btn_health_fix2: HWND,

    // Conditional banners
    lbl_env_banner: HWND,
    btn_env_install: HWND,
    lbl_lfs_banner: HWND,
    btn_lfs_track: HWND,

    // Tab 1 controls
    lbl_branch: HWND,
    branch_combo: HWND,
    btn_branch_switch: HWND,
    lbl_summary: HWND,
    lbl_ci_badge: HWND,
    lbl_sc_title: HWND,
    sc_list: HWND,
    lbl_diff_title: HWND,
    btn_diff_popout: HWND,
    diff_list: HWND,
    lbl_commit: HWND,
    commit_edit: HWND,
    lbl_tag: HWND,
    tag_edit: HWND,
    chk_push_tag: HWND,
    chk_auto_ign: HWND,
    btn_smart_sync: HWND,
    btn_pull: HWND,
    btn_fetch: HWND,
    btn_stash: HWND,
    btn_stash_pop: HWND,
    btn_undo: HWND,
    btn_force_push: HWND,
    btn_open_ign: HWND,
    lbl_log: HWND,
    log_edit: HWND,

    // Tab 2 controls
    lbl_act_repo: HWND,
    lbl_act_token: HWND,
    act_token_edit: HWND,
    btn_act_save_pat: HWND,
    btn_act_clear_pat: HWND,
    btn_act_refresh: HWND,
    btn_act_open_web: HWND,
    chk_act_poll: HWND,
    act_output: HWND,

    // Tab 3 controls
    btn_dash_scan: HWND,
    btn_dash_fetch_all: HWND,
    dash_output: HWND,

    // Tab 4 controls
    btn_ign_browse_files: HWND,
    btn_ign_browse_folder: HWND,
    btn_ign_refresh_tree: HWND,
    chk_ign_show_ignored: HWND,
    ign_tree_list: HWND,
    btn_ign_add_path: HWND,
    btn_ign_add_ext: HWND,
    lbl_ign_tpl: HWND,
    ign_tpl_btns: [HWND; 6],
    ign_editor: HWND,
    btn_ign_save: HWND,
    btn_ign_untrack: HWND,
    btn_ign_reload: HWND,
}

impl AppState {
    fn scale(&self, dip: i32) -> i32 {
        ((dip as f32) * (self.dpi as f32) / 96.0).round() as i32
    }

    fn post_event(tx: &Sender<UiEvent>, hwnd_raw: isize, ev: UiEvent) {
        let _ = tx.send(ev);
        unsafe {
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_UI_EVENT, WPARAM(0), LPARAM(0));
        }
    }

    fn append_log(&self, line: &str) {
        let mut cur = get_text(self.log_edit);
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push_str("\r\n");
        }
        cur.push_str(&line.replace('\n', "\r\n"));
        if cur.len() > 28_000 {
            let start = cur.len() - 24_000;
            cur = cur[start..].to_owned();
        }
        set_text(self.log_edit, &cur);
    }

    fn is_conflict_risk(&self) -> bool {
        matches!(self.health, RepoHealthState::ConflictRisk { .. })
    }

    fn apply_i18n(&self) {
        set_text(self.hwnd, self.i18n.t("app.title"));
        set_text(self.tab_btns[0], self.i18n.t("tab.push"));
        set_text(self.tab_btns[1], self.i18n.t("tab.actions"));
        set_text(self.tab_btns[2], self.i18n.t("tab.dashboard"));
        set_text(self.tab_btns[3], self.i18n.t("tab.gitignore"));

        set_text(self.lbl_repo, self.i18n.t("repo.label"));
        set_text(self.btn_browse, self.i18n.t("btn.browse"));
        set_text(self.btn_refresh, self.i18n.t("btn.refresh"));
        set_text(self.lbl_remote, self.i18n.t("remote.label"));
        set_text(self.btn_remote_edit, self.i18n.t("remote.edit"));
        set_text(self.btn_remote_copy, self.i18n.t("remote.copy"));
        set_text(self.btn_remote_save, self.i18n.t("remote.save"));
        set_text(self.btn_remote_cancel, self.i18n.t("remote.cancel"));
        set_text(self.chk_private, self.i18n.t("remote.private"));
        set_text(self.btn_env_install, self.i18n.t("env.install_btn"));
        set_text(self.btn_lfs_track, self.i18n.t("lfs.track_btn"));

        set_text(self.lbl_branch, self.i18n.t("branch.label"));
        set_text(self.btn_branch_switch, self.i18n.t("branch.switch"));
        set_text(self.lbl_sc_title, self.i18n.t("sc.title"));
        set_text(self.btn_diff_popout, self.i18n.t("diff.popout"));
        set_text(self.lbl_commit, self.i18n.t("commit.label"));
        set_text(self.lbl_tag, self.i18n.t("tag.label"));
        set_text(self.chk_push_tag, self.i18n.t("chk.push_tag"));
        set_text(self.chk_auto_ign, self.i18n.t("chk.auto_ignore"));
        set_text(self.btn_pull, self.i18n.t("btn.pull"));
        set_text(self.btn_fetch, self.i18n.t("btn.fetch"));
        set_text(self.btn_stash, self.i18n.t("btn.stash"));
        set_text(self.btn_stash_pop, self.i18n.t("btn.stash_pop"));
        set_text(self.btn_undo, self.i18n.t("btn.undo"));
        set_text(self.btn_force_push, self.i18n.t("btn.force_push"));
        set_text(self.btn_open_ign, self.i18n.t("btn.open_gitignore"));
        set_text(self.lbl_log, self.i18n.t("log.label"));

        set_text(self.lbl_act_token, self.i18n.t("act.token_label"));
        set_text(self.btn_act_save_pat, self.i18n.t("act.save_token"));
        set_text(self.btn_act_clear_pat, self.i18n.t("act.clear_token"));
        set_text(self.btn_act_refresh, self.i18n.t("act.refresh"));
        set_text(self.btn_act_open_web, self.i18n.t("act.open_web"));
        set_text(self.chk_act_poll, self.i18n.t("act.auto_poll"));

        set_text(self.btn_dash_scan, self.i18n.t("dash.scan"));
        set_text(self.btn_dash_fetch_all, self.i18n.t("dash.fetch_all"));

        set_text(self.btn_ign_browse_files, self.i18n.t("ign.browse_files"));
        set_text(self.btn_ign_browse_folder, self.i18n.t("ign.browse_folder"));
        set_text(self.btn_ign_refresh_tree, self.i18n.t("ign.refresh_tree"));
        set_text(self.chk_ign_show_ignored, self.i18n.t("ign.show_ignored"));
        set_text(self.lbl_ign_tpl, self.i18n.t("ign.templates"));
        set_text(self.btn_ign_save, self.i18n.t("ign.save"));
        set_text(self.btn_ign_untrack, self.i18n.t("ign.untrack"));
        set_text(self.btn_ign_reload, self.i18n.t("ign.reload"));

        self.refresh_dynamic_labels();
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, true);
        }
    }

    fn refresh_dynamic_labels(&self) {
        // Remote save & push button label depends on repo health
        let sp_key = match self.health {
            RepoHealthState::NotAGitRepo => "remote.init_push",
            RepoHealthState::NoRemoteLinked => "remote.link_push",
            _ => "remote.save_push",
        };
        set_text(self.btn_remote_savepush, self.i18n.t(sp_key));

        // Remote view text + health badge
        let badge = match &self.health {
            RepoHealthState::NotAGitRepo => self.i18n.t("health.not_git"),
            RepoHealthState::NoRemoteLinked => self.i18n.t("health.no_remote"),
            RepoHealthState::AuthRequired { .. } => self.i18n.t("health.auth_req"),
            RepoHealthState::RemoteNotFound { .. } => self.i18n.t("health.not_found"),
            RepoHealthState::ConflictRisk { .. } => self.i18n.t("health.conflict"),
            RepoHealthState::ConnectedPrivate { .. } => self.i18n.t("health.connected_priv"),
            RepoHealthState::ConnectedPublic { .. } => self.i18n.t("health.connected_pub"),
            RepoHealthState::Connected { .. } => self.i18n.t("health.connected"),
        };
        let url_part = self.health.remote_url().unwrap_or("(none)");
        set_text(self.lbl_remote_view, &format!("{url_part}   [{badge}]"));

        // Contextual health auto-fix buttons
        match &self.health {
            RepoHealthState::NotAGitRepo => {
                set_text(self.btn_health_fix, self.i18n.t("fix.init_git"));
                set_text(self.btn_health_fix2, self.i18n.t("fix.create_gh"));
            }
            RepoHealthState::NoRemoteLinked | RepoHealthState::RemoteNotFound { .. } => {
                set_text(self.btn_health_fix, self.i18n.t("fix.create_gh"));
            }
            RepoHealthState::AuthRequired { .. } => {
                set_text(self.btn_health_fix, self.i18n.t("fix.login_gh"));
                set_text(self.btn_health_fix2, self.i18n.t("fix.set_pat"));
            }
            _ => {}
        }

        // Main Smart Sync button transforms to orange ConflictRisk action when Behind>0 && Dirty>0
        if self.is_conflict_risk() {
            set_text(self.btn_smart_sync, self.i18n.t("btn.conflict_sync"));
        } else {
            set_text(self.btn_smart_sync, self.i18n.t("btn.smart_sync"));
        }

        // Summary + CI badge
        let dirty = (self.parsed_status.staged_files.len() + self.parsed_status.unstaged_files.len()).to_string();
        let ahead = self.ahead.to_string();
        let behind = self.behind.to_string();
        let stash = self.stash_count.to_string();
        let summary = self.i18n.tf(
            "summary.fmt",
            &[
                ("branch", &self.current_branch),
                ("dirty", &dirty),
                ("ahead", &ahead),
                ("behind", &behind),
                ("stash", &stash),
            ],
        );
        set_text(self.lbl_summary, &summary);

        let ci_txt = match &self.ci_state {
            CiPollState::Idle => self.i18n.t("ci.idle").to_owned(),
            CiPollState::Building(n) => format!("{} ({n})", self.i18n.t("ci.building")),
            CiPollState::Passed(n) => format!("{} ({n})", self.i18n.t("ci.passed")),
            CiPollState::Failed(n) => format!("{} ({n})", self.i18n.t("ci.failed")),
        };
        set_text(self.lbl_ci_badge, &ci_txt);

        // Diff title
        let dt = if self.diff_title.is_empty() {
            self.i18n.t("diff.title").to_owned()
        } else {
            format!("{} — {}", self.i18n.t("diff.title"), self.diff_title)
        };
        set_text(self.lbl_diff_title, &dt);

        // Actions repo header
        let or = self.owner_repo.as_deref().unwrap_or("(no GitHub remote)");
        set_text(self.lbl_act_repo, &self.i18n.tf("act.repo_label", &[("repo", or)]));

        // Banners
        if !self.env_banner_msg.is_empty() {
            set_text(self.lbl_env_banner, &self.env_banner_msg);
        } else if self.env_status.git_version.is_none() {
            set_text(self.lbl_env_banner, self.i18n.t("env.missing_git"));
        } else if self.env_status.lfs_version.is_none() {
            set_text(self.lbl_env_banner, self.i18n.t("env.missing_lfs"));
        }
        if let Some((f, sz)) = self.parsed_status.large_files.first() {
            let mb = format!("{:.1}", (*sz as f64) / (1024.0 * 1024.0));
            set_text(
                self.lbl_lfs_banner,
                &self.i18n.tf("lfs.large_warn", &[("file", f), ("mb", &mb)]),
            );
        }
    }

    fn rebuild_source_list(&mut self) {
        self.source_rows = build_source_rows(
            &self.parsed_status.staged_files,
            &self.parsed_status.unstaged_files,
            self.staged_expanded,
            self.unstaged_expanded,
        );
        unsafe {
            SendMessageW(self.sc_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            let empty = to_wide("");
            for _ in &self.source_rows {
                SendMessageW(
                    self.sc_list,
                    LB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(empty.as_ptr() as isize),
                );
            }
            let _ = InvalidateRect(self.sc_list, None, true);
        }
    }

    fn populate_diff_list(&mut self, title: String, lines: Vec<DiffLine>) {
        self.diff_title = title;
        self.diff_lines = lines;
        unsafe {
            SendMessageW(self.diff_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            let empty = to_wide("");
            for _ in &self.diff_lines {
                SendMessageW(
                    self.diff_list,
                    LB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(empty.as_ptr() as isize),
                );
            }
            let _ = InvalidateRect(self.diff_list, None, true);
        }
        self.refresh_dynamic_labels();
    }

    fn populate_recent_combo(&self) {
        unsafe {
            SendMessageW(self.repo_combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for r in &self.cfg.recent_repos {
                let w = to_wide(r);
                SendMessageW(self.repo_combo, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
            }
            let cur = self.current_root.to_string_lossy();
            set_text(self.repo_combo, &cur);
        }
    }

    fn show_ctrl(h: HWND, vis: bool) {
        unsafe {
            let _ = ShowWindow(h, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    fn layout(&self) {
        let mut cr = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut cr);
        }
        let w = (cr.right - cr.left).max(self.scale(780));
        let h = (cr.bottom - cr.top).max(self.scale(560));
        let s = |d: i32| self.scale(d);
        let pad = s(12);
        let mv = |hwnd: HWND, x: i32, y: i32, cw: i32, ch: i32| unsafe {
            let _ = MoveWindow(hwnd, x, y, cw.max(10), ch.max(10), true);
        };

        // Row 1: Top Tabs + Language selector
        let mut y = s(10);
        let tab_h = s(30);
        let lang_w = s(112);
        let tab_w = ((w - pad * 2 - lang_w - s(24)) / 4).max(s(120));
        for (i, &btn) in self.tab_btns.iter().enumerate() {
            mv(btn, pad + (i as i32) * (tab_w + s(6)), y, tab_w, tab_h);
        }
        mv(self.lang_combo, w - pad - lang_w, y + s(2), lang_w, s(120));
        y += tab_h + s(10);

        // Row 2: Repository path selector
        let row_h = s(28);
        let lbl_w = s(108);
        let btn_w = s(86);
        mv(self.lbl_repo, pad, y + s(4), lbl_w, s(22));
        let repo_w = w - pad * 2 - lbl_w - btn_w * 2 - s(16);
        mv(self.repo_combo, pad + lbl_w + s(4), y, repo_w, s(220));
        mv(self.btn_browse, w - pad - btn_w * 2 - s(6), y, btn_w, row_h);
        mv(self.btn_refresh, w - pad - btn_w, y, btn_w, row_h);
        y += row_h + s(8);

        // Row 3: Permanent Editable Remote (origin) bar
        mv(self.lbl_remote, pad, y + s(4), lbl_w, s(22));
        let rx = pad + lbl_w + s(4);
        let rw = w - rx - pad;
        let show_fix1 = matches!(
            self.health,
            RepoHealthState::NotAGitRepo
                | RepoHealthState::NoRemoteLinked
                | RepoHealthState::RemoteNotFound { .. }
                | RepoHealthState::AuthRequired { .. }
        );
        let show_fix2 = matches!(
            self.health,
            RepoHealthState::NotAGitRepo | RepoHealthState::AuthRequired { .. }
        );

        if self.remote_edit_mode {
            Self::show_ctrl(self.lbl_remote_view, false);
            Self::show_ctrl(self.btn_remote_edit, false);
            Self::show_ctrl(self.btn_remote_copy, false);
            Self::show_ctrl(self.btn_health_fix, false);
            Self::show_ctrl(self.btn_health_fix2, false);

            Self::show_ctrl(self.remote_edit_box, true);
            Self::show_ctrl(self.chk_private, true);
            Self::show_ctrl(self.btn_remote_save, true);
            Self::show_ctrl(self.btn_remote_savepush, true);
            Self::show_ctrl(self.btn_remote_cancel, true);

            let priv_w = s(118);
            let save_w = s(86);
            let sp_w = s(134);
            let cancel_w = s(68);
            let right_total = priv_w + save_w + sp_w + cancel_w + s(18);
            mv(self.remote_edit_box, rx, y, (rw - right_total).max(s(140)), row_h);
            let mut bx = w - pad - right_total + s(6);
            mv(self.chk_private, bx, y + s(3), priv_w, s(22));
            bx += priv_w + s(4);
            mv(self.btn_remote_save, bx, y, save_w, row_h);
            bx += save_w + s(4);
            mv(self.btn_remote_savepush, bx, y, sp_w, row_h);
            bx += sp_w + s(4);
            mv(self.btn_remote_cancel, bx, y, cancel_w, row_h);
        } else {
            Self::show_ctrl(self.remote_edit_box, false);
            Self::show_ctrl(self.chk_private, false);
            Self::show_ctrl(self.btn_remote_save, false);
            Self::show_ctrl(self.btn_remote_savepush, false);
            Self::show_ctrl(self.btn_remote_cancel, false);

            Self::show_ctrl(self.lbl_remote_view, true);
            Self::show_ctrl(self.btn_remote_edit, true);
            Self::show_ctrl(self.btn_remote_copy, true);
            Self::show_ctrl(self.btn_health_fix, show_fix1);
            Self::show_ctrl(self.btn_health_fix2, show_fix2);

            let copy_w = s(66);
            let edit_w = s(82);
            let fix_w = s(118);
            let mut right_used = copy_w + edit_w + s(8);
            if show_fix1 {
                right_used += fix_w + s(4);
            }
            if show_fix2 {
                right_used += fix_w + s(4);
            }
            mv(self.lbl_remote_view, rx, y + s(4), (rw - right_used - s(8)).max(s(120)), s(22));
            let mut bx = w - pad - right_used;
            if show_fix1 {
                mv(self.btn_health_fix, bx, y, fix_w, row_h);
                bx += fix_w + s(4);
            }
            if show_fix2 {
                mv(self.btn_health_fix2, bx, y, fix_w, row_h);
                bx += fix_w + s(4);
            }
            mv(self.btn_remote_edit, bx, y, edit_w, row_h);
            bx += edit_w + s(4);
            mv(self.btn_remote_copy, bx, y, copy_w, row_h);
        }
        y += row_h + s(6);

        // Conditional Banner 1: Missing Git or Git LFS
        let show_env = !self.env_status.is_ready() || !self.env_banner_msg.is_empty();
        Self::show_ctrl(self.lbl_env_banner, show_env);
        Self::show_ctrl(self.btn_env_install, show_env && !self.env_status.is_ready());
        if show_env {
            let ibw = s(170);
            mv(self.lbl_env_banner, pad, y + s(4), w - pad * 2 - ibw - s(8), s(22));
            mv(self.btn_env_install, w - pad - ibw, y, ibw, row_h);
            y += row_h + s(6);
        }

        // Conditional Banner 2: >95MB Large File LFS Guard
        let show_lfs = !self.parsed_status.large_files.is_empty();
        Self::show_ctrl(self.lbl_lfs_banner, show_lfs);
        Self::show_ctrl(self.btn_lfs_track, show_lfs);
        if show_lfs {
            let lbw = s(160);
            mv(self.lbl_lfs_banner, pad, y + s(4), w - pad * 2 - lbw - s(8), s(22));
            mv(self.btn_lfs_track, w - pad - lbw, y, lbw, row_h);
            y += row_h + s(6);
        }

        // Toggle tab visibility
        let t0 = self.active_tab == 0;
        let t1 = self.active_tab == 1;
        let t2 = self.active_tab == 2;
        let t3 = self.active_tab == 3;

        for c in [
            self.lbl_branch,
            self.branch_combo,
            self.btn_branch_switch,
            self.lbl_summary,
            self.lbl_ci_badge,
            self.lbl_sc_title,
            self.sc_list,
            self.lbl_diff_title,
            self.btn_diff_popout,
            self.diff_list,
            self.lbl_commit,
            self.commit_edit,
            self.lbl_tag,
            self.tag_edit,
            self.chk_push_tag,
            self.chk_auto_ign,
            self.btn_smart_sync,
            self.btn_pull,
            self.btn_fetch,
            self.btn_stash,
            self.btn_stash_pop,
            self.btn_undo,
            self.btn_force_push,
            self.btn_open_ign,
            self.lbl_log,
            self.log_edit,
        ] {
            Self::show_ctrl(c, t0);
        }
        for c in [
            self.lbl_act_repo,
            self.lbl_act_token,
            self.act_token_edit,
            self.btn_act_save_pat,
            self.btn_act_clear_pat,
            self.btn_act_refresh,
            self.btn_act_open_web,
            self.chk_act_poll,
            self.act_output,
        ] {
            Self::show_ctrl(c, t1);
        }
        for c in [self.btn_dash_scan, self.btn_dash_fetch_all, self.dash_output] {
            Self::show_ctrl(c, t2);
        }
        for c in [
            self.btn_ign_browse_files,
            self.btn_ign_browse_folder,
            self.btn_ign_refresh_tree,
            self.chk_ign_show_ignored,
            self.ign_tree_list,
            self.btn_ign_add_path,
            self.btn_ign_add_ext,
            self.lbl_ign_tpl,
            self.ign_editor,
            self.btn_ign_save,
            self.btn_ign_untrack,
            self.btn_ign_reload,
        ] {
            Self::show_ctrl(c, t3);
        }
        for &b in &self.ign_tpl_btns {
            Self::show_ctrl(b, t3);
        }

        let content_h = (h - y - pad).max(s(220));
        let full_w = w - pad * 2;

        if t0 {
            // Branch + Summary + CI Badge
            let br_lbl_w = s(64);
            let br_cmb_w = s(170);
            let br_btn_w = s(106);
            let ci_w = s(180);
            mv(self.lbl_branch, pad, y + s(4), br_lbl_w, s(22));
            mv(self.branch_combo, pad + br_lbl_w, y, br_cmb_w, s(180));
            mv(self.btn_branch_switch, pad + br_lbl_w + br_cmb_w + s(6), y, br_btn_w, row_h);
            let sum_x = pad + br_lbl_w + br_cmb_w + br_btn_w + s(16);
            mv(self.lbl_summary, sum_x, y + s(4), (w - pad - ci_w - sum_x - s(8)).max(s(120)), s(22));
            mv(self.lbl_ci_badge, w - pad - ci_w, y + s(4), ci_w, s(22));
            y += row_h + s(8);

            // Split pane: Left = Source Control (42%), Right = Inline Diff Viewer (58%)
            let bottom_block_h = s(206);
            let split_h = (h - y - bottom_block_h - pad).max(s(140));
            let left_w = ((full_w as f32) * 0.42) as i32;
            let right_x = pad + left_w + s(10);
            let right_w = full_w - left_w - s(10);
            let pop_w = s(112);

            mv(self.lbl_sc_title, pad, y, left_w, s(20));
            mv(self.lbl_diff_title, right_x, y, right_w - pop_w - s(6), s(20));
            mv(self.btn_diff_popout, w - pad - pop_w, y - s(2), pop_w, s(24));
            y += s(24);
            let list_h = (split_h - s(24)).max(s(110));
            mv(self.sc_list, pad, y, left_w, list_h);
            mv(self.diff_list, right_x, y, right_w, list_h);
            y += list_h + s(8);

            // Commit + Tag + Checkboxes
            let msg_lbl_w = s(112);
            let tag_lbl_w = s(68);
            let tag_w = s(92);
            let chk_w = s(112);
            let msg_w = (full_w - msg_lbl_w - tag_lbl_w - tag_w - chk_w * 2 - s(20)).max(s(140));
            mv(self.lbl_commit, pad, y + s(4), msg_lbl_w, s(22));
            mv(self.commit_edit, pad + msg_lbl_w, y, msg_w, row_h);
            let mut cx = pad + msg_lbl_w + msg_w + s(8);
            mv(self.lbl_tag, cx, y + s(4), tag_lbl_w, s(22));
            cx += tag_lbl_w;
            mv(self.tag_edit, cx, y, tag_w, row_h);
            cx += tag_w + s(8);
            mv(self.chk_push_tag, cx, y + s(3), chk_w, s(22));
            cx += chk_w + s(4);
            mv(self.chk_auto_ign, cx, y + s(3), chk_w, s(22));
            y += row_h + s(8);

            // Action Buttons row: Main Smart Sync (or Orange ConflictRisk) + secondary tools
            let main_w = s(250);
            mv(self.btn_smart_sync, pad, y, main_w, s(32));
            let sec_btns = [
                self.btn_pull,
                self.btn_fetch,
                self.btn_stash,
                self.btn_stash_pop,
                self.btn_undo,
                self.btn_force_push,
                self.btn_open_ign,
            ];
            let sec_avail = full_w - main_w - s(8);
            let sbw = ((sec_avail - s(6) * 6) / 7).max(s(66));
            for (i, &b) in sec_btns.iter().enumerate() {
                mv(b, pad + main_w + s(8) + (i as i32) * (sbw + s(6)), y, sbw, s(32));
            }
            y += s(38);

            // Output Log
            mv(self.lbl_log, pad, y, full_w, s(18));
            y += s(20);
            mv(self.log_edit, pad, y, full_w, (h - y - pad).max(s(70)));
        } else if t1 {
            mv(self.lbl_act_repo, pad, y, full_w, s(22));
            y += s(26);
            let tlbl_w = s(185);
            let b_w = s(92);
            let poll_w = s(126);
            let tok_w = (full_w - tlbl_w - b_w * 4 - poll_w - s(24)).max(s(120));
            mv(self.lbl_act_token, pad, y + s(4), tlbl_w, s(22));
            mv(self.act_token_edit, pad + tlbl_w, y, tok_w, row_h);
            let mut bx = pad + tlbl_w + tok_w + s(6);
            mv(self.btn_act_save_pat, bx, y, b_w, row_h);
            bx += b_w + s(4);
            mv(self.btn_act_clear_pat, bx, y, b_w, row_h);
            bx += b_w + s(4);
            mv(self.btn_act_refresh, bx, y, b_w, row_h);
            bx += b_w + s(4);
            mv(self.btn_act_open_web, bx, y, b_w, row_h);
            bx += b_w + s(6);
            mv(self.chk_act_poll, bx, y + s(3), poll_w, s(22));
            y += row_h + s(10);
            mv(self.act_output, pad, y, full_w, (h - y - pad).max(s(180)));
        } else if t2 {
            let bw = s(156);
            mv(self.btn_dash_scan, pad, y, bw, s(30));
            mv(self.btn_dash_fetch_all, pad + bw + s(8), y, bw, s(30));
            y += s(38);
            mv(self.dash_output, pad, y, full_w, (h - y - pad).max(s(200)));
        } else if t3 {
            // Split View: Left = Interactive File/Folder Browser (44%), Right = .gitignore Editor (56%)
            let left_w = ((full_w as f32) * 0.44) as i32;
            let rx = pad + left_w + s(12);
            let rw = full_w - left_w - s(12);

            // Left toolbar
            let b1 = s(112);
            let b2 = s(118);
            let b3 = s(92);
            mv(self.btn_ign_browse_files, pad, y, b1, row_h);
            mv(self.btn_ign_browse_folder, pad + b1 + s(6), y, b2, row_h);
            mv(self.btn_ign_refresh_tree, pad + b1 + b2 + s(12), y, b3, row_h);
            mv(
                self.chk_ign_show_ignored,
                pad + b1 + b2 + b3 + s(18),
                y + s(3),
                (left_w - b1 - b2 - b3 - s(18)).max(s(90)),
                s(22),
            );
            let tree_y = y + row_h + s(8);
            let tree_h = (content_h - row_h * 2 - s(24)).max(s(140));
            mv(self.ign_tree_list, pad, tree_y, left_w, tree_h);
            let ab_w = (left_w - s(6)) / 2;
            mv(self.btn_ign_add_path, pad, tree_y + tree_h + s(6), ab_w, row_h);
            mv(self.btn_ign_add_ext, pad + ab_w + s(6), tree_y + tree_h + s(6), ab_w, row_h);

            // Right templates + editor + save/untrack/reload
            mv(self.lbl_ign_tpl, rx, y, rw, s(20));
            let tpl_y = y + s(22);
            let tw = ((rw - s(5) * 5) / 6).max(s(64));
            for (i, &b) in self.ign_tpl_btns.iter().enumerate() {
                mv(b, rx + (i as i32) * (tw + s(5)), tpl_y, tw, s(26));
            }
            let ed_y = tpl_y + s(32);
            let ed_h = (h - ed_y - row_h - s(12) - pad).max(s(140));
            mv(self.ign_editor, rx, ed_y, rw, ed_h);
            let save_y = ed_y + ed_h + s(8);
            let sw1 = s(126);
            let sw2 = s(210);
            let sw3 = s(92);
            mv(self.btn_ign_save, rx, save_y, sw1, row_h);
            mv(self.btn_ign_untrack, rx + sw1 + s(8), save_y, sw2, row_h);
            mv(self.btn_ign_reload, rx + sw1 + sw2 + s(16), save_y, sw3, row_h);
        }
    }

    fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        let en = !busy;
        for h in [
            self.btn_refresh,
            self.btn_smart_sync,
            self.btn_pull,
            self.btn_fetch,
            self.btn_stash,
            self.btn_stash_pop,
            self.btn_undo,
            self.btn_force_push,
            self.btn_remote_save,
            self.btn_remote_savepush,
        ] {
            unsafe {
                let _ = EnableWindow(h, en);
            }
        }
    }

    fn spawn_env_check(&self) {
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let st = check_git_environment();
            Self::post_event(&tx, hwnd_raw, UiEvent::EnvChecked(st));
        });
    }

    fn spawn_refresh_repo(&mut self, dir: PathBuf) {
        self.current_root = dir.clone();
        self.cfg.push_recent(&dir.to_string_lossy());
        self.populate_recent_combo();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let root = git_toplevel(&dir).map(PathBuf::from).unwrap_or(dir);
            let branch = run_git(&root, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|_| "main".to_owned());
            let branches: Vec<String> = run_git(&root, &["branch", "--format=%(refname:short)"])
                .map(|s| {
                    s.lines()
                        .map(|l| l.trim().to_owned())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let (ahead, behind) = run_git(
                &root,
                &["rev-list", "--left-right", "--count", "HEAD...@{u}"],
            )
            .ok()
            .and_then(|s| {
                let mut p = s.split_whitespace();
                let a = p.next()?.parse().ok()?;
                let b = p.next()?.parse().ok()?;
                Some((a, b))
            })
            .unwrap_or((0, 0));
            let stash_count = run_git(&root, &["stash", "list"])
                .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                .unwrap_or(0);
            let parsed = query_status(&root).unwrap_or_default();
            let dirty = parsed.staged_files.len() + parsed.unstaged_files.len();
            let health = check_remote_health(&root, ahead, behind, dirty);
            let owner_repo = health.remote_url().and_then(parse_github_owner_repo);

            Self::post_event(
                &tx,
                hwnd_raw,
                UiEvent::RepoRefreshed(RepoSnapshot {
                    root,
                    branch,
                    branches,
                    ahead,
                    behind,
                    stash_count,
                    parsed,
                    health,
                    owner_repo,
                }),
            );
        });
    }

    fn spawn_load_diff(&self, entry: FileEntry) {
        let root = self.current_root.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let is_untracked = entry.status == git::status::FileStatus::Untracked;
            let raw = get_file_diff(&root, &entry.path, entry.staged, is_untracked)
                .unwrap_or_else(|e| format!("@@ Error loading diff: {e} @@"));
            let lines = if raw.trim().is_empty() {
                parse_diff("@@ (No textual diff — file may be empty or mode-only change) @@")
            } else {
                parse_diff(&raw)
            };
            let title = if entry.staged {
                format!("{} (Staged)", entry.path)
            } else {
                entry.path
            };
            Self::post_event(&tx, hwnd_raw, UiEvent::DiffLoaded { title, lines });
        });
    }

    fn spawn_ci_poll(&self) {
        let root = self.current_root.clone();
        let owner_repo = self.owner_repo.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        Self::post_event(
            &tx,
            hwnd_raw,
            UiEvent::CiUpdated(CiPollState::Building("Checking...".to_owned())),
        );
        thread::spawn(move || {
            for attempt in 0..8 {
                if attempt > 0 {
                    thread::sleep(Duration::from_secs(6));
                }
                let st = poll_latest_ci_status(&root, owner_repo.as_deref());
                let done = matches!(st, CiPollState::Passed(_) | CiPollState::Failed(_));
                Self::post_event(&tx, hwnd_raw, UiEvent::CiUpdated(st));
                if done {
                    break;
                }
            }
        });
    }

    fn spawn_load_gitignore_and_tree(&self) {
        let root = self.current_root.clone();
        let show_ign = unsafe { SendMessageW(self.chk_ign_show_ignored, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0 };
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let content = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
            Self::post_event(&tx, hwnd_raw, UiEvent::GitIgnoreLoaded(content));
            let tree = scan_repo_tree(&root, show_ign);
            Self::post_event(&tx, hwnd_raw, UiEvent::TreeLoaded(tree));
        });
    }

    fn spawn_smart_sync(&mut self) {
        self.set_busy(true);
        let root = self.current_root.clone();
        let branch = get_text(self.branch_combo);
        let msg = get_text(self.commit_edit);
        let tag = get_text(self.tag_edit);
        let push_tag = unsafe { SendMessageW(self.chk_push_tag, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0 };
        let auto_ign = unsafe { SendMessageW(self.chk_auto_ign, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0 };
        let conflict_risk = self.is_conflict_risk();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;

        thread::spawn(move || {
            let emit = |s: &str| Self::post_event(&tx, hwnd_raw, UiEvent::LogLine(s.to_owned()));
            let branch = if branch.trim().is_empty() {
                "main".to_owned()
            } else {
                branch.trim().to_owned()
            };

            if auto_ign {
                if let Ok(n) = check_and_untrack_cached(&root) {
                    if n > 0 {
                        emit(&format!(">> Auto .gitignore untracked {n} newly-ignored file(s)."));
                    }
                }
            }

            let mut stashed = false;
            if conflict_risk {
                emit(">> ConflictRisk detected (Behind > 0 & Dirty > 0): Auto Stash -> Pull Rebase -> Pop & Push");
                if run_git(&root, &["stash", "push", "-u", "-m", "GitPushGUI auto-stash"]).is_ok() {
                    stashed = true;
                    emit(">> Stashed local changes.");
                }
            } else {
                // Stage & commit dirty changes before pull --rebase
                if let Ok(st) = query_status(&root) {
                    if !st.staged_files.is_empty() || !st.unstaged_files.is_empty() {
                        if st.staged_files.is_empty() {
                            emit(">> git add -A");
                            if let Err(e) = run_git(&root, &["add", "-A"]) {
                                Self::post_event(
                                    &tx,
                                    hwnd_raw,
                                    UiEvent::OpFinished {
                                        refresh_repo: true,
                                        start_ci_poll: false,
                                        message: format!("ERROR: {e}"),
                                    },
                                );
                                return;
                            }
                        }
                        let cmsg = if msg.trim().is_empty() {
                            "chore: update".to_owned()
                        } else {
                            msg.trim().to_owned()
                        };
                        emit(&format!(">> git commit -m \"{cmsg}\""));
                        if let Err(e) = run_git(&root, &["commit", "-m", &cmsg]) {
                            emit(&format!("Commit note: {e}"));
                        }
                    }
                }
            }

            emit(&format!(">> git pull --rebase --autostash origin {branch}"));
            if let Err(e) = run_git(&root, &["pull", "--rebase", "--autostash", "origin", &branch]) {
                emit(&format!("Pull note: {e}"));
            }

            if stashed {
                emit(">> git stash pop");
                if let Err(e) = run_git(&root, &["stash", "pop"]) {
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: format!("Stash pop conflict — resolve manually: {e}"),
                        },
                    );
                    return;
                }
                let _ = run_git(&root, &["add", "-A"]);
                let cmsg = if msg.trim().is_empty() {
                    "chore: sync after rebase".to_owned()
                } else {
                    msg.trim().to_owned()
                };
                let _ = run_git(&root, &["commit", "-m", &cmsg]);
            }

            emit(&format!(">> git push -u origin {branch}"));
            match run_git(&root, &["push", "-u", "origin", &branch]) {
                Ok(out) => {
                    if !out.trim().is_empty() {
                        emit(out.trim());
                    }
                    if push_tag && !tag.trim().is_empty() {
                        let t = tag.trim();
                        let _ = run_git(&root, &["tag", "-a", t, "-m", t]);
                        let _ = run_git(&root, &["push", "origin", t]);
                        emit(&format!(">> Pushed tag {t}"));
                    }
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: true,
                            message: "Sync & Push completed successfully!".to_owned(),
                        },
                    );
                }
                Err(e) => {
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: format!("Push failed: {e}"),
                        },
                    );
                }
            }
        });
    }

    fn handle_ui_event(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::EnvChecked(st) => {
                self.env_status = st;
                self.env_banner_msg.clear();
                self.refresh_dynamic_labels();
                self.layout();
            }
            UiEvent::InstallProgress(stage) => {
                self.env_banner_msg = match stage {
                    InstallStage::RunningWinget(id) => format!("Installing {id} via winget..."),
                    InstallStage::QueryingRelease(n) => format!("Querying latest {n} release..."),
                    InstallStage::Downloading { name, done, total } => {
                        if total > 0 {
                            let pct = (done as f64 / total as f64) * 100.0;
                            format!(
                                "Downloading {name}: {pct:.0}% ({} / {})",
                                human_size(done),
                                human_size(total)
                            )
                        } else {
                            format!("Downloading {name}: {}", human_size(done))
                        }
                    }
                    InstallStage::Installing(n) => format!("Running silent installer: {n}..."),
                    InstallStage::RefreshingPath => "Hot-reloading Windows Registry PATH...".to_owned(),
                };
                self.refresh_dynamic_labels();
                self.layout();
            }
            UiEvent::InstallFinished(res) => {
                match res {
                    Ok(st) => {
                        self.env_status = st;
                        self.env_banner_msg.clear();
                        self.append_log(">> Git & Git LFS installed and PATH hot-reloaded!");
                        let root = self.current_root.clone();
                        self.spawn_refresh_repo(root);
                    }
                    Err(e) => {
                        self.env_banner_msg = format!("Install error: {e}");
                        self.append_log(&format!("Install error: {e}"));
                    }
                }
                self.refresh_dynamic_labels();
                self.layout();
            }
            UiEvent::RepoRefreshed(snap) => {
                self.current_root = snap.root;
                self.current_branch = snap.branch.clone();
                self.ahead = snap.ahead;
                self.behind = snap.behind;
                self.stash_count = snap.stash_count;
                self.parsed_status = snap.parsed;
                self.health = snap.health;
                self.owner_repo = snap.owner_repo;

                // Automatically enter Remote Edit Mode when NotAGitRepo or NoRemoteLinked
                self.remote_edit_mode = matches!(
                    self.health,
                    RepoHealthState::NotAGitRepo | RepoHealthState::NoRemoteLinked
                );
                if let Some(u) = self.health.remote_url() {
                    set_text(self.remote_edit_box, u);
                } else {
                    set_text(self.remote_edit_box, "");
                }

                unsafe {
                    SendMessageW(self.branch_combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
                    for b in &snap.branches {
                        let w = to_wide(b);
                        SendMessageW(
                            self.branch_combo,
                            CB_ADDSTRING,
                            WPARAM(0),
                            LPARAM(w.as_ptr() as isize),
                        );
                    }
                }
                set_text(self.branch_combo, &snap.branch);

                self.rebuild_source_list();
                self.refresh_dynamic_labels();
                self.layout();
                unsafe {
                    let _ = InvalidateRect(self.btn_smart_sync, None, true);
                }
            }
            UiEvent::DiffLoaded { title, lines } => {
                self.populate_diff_list(title, lines);
            }
            UiEvent::LogLine(line) => {
                self.append_log(&line);
            }
            UiEvent::OpFinished {
                refresh_repo,
                start_ci_poll,
                message,
            } => {
                self.set_busy(false);
                if !message.is_empty() {
                    self.append_log(&message);
                }
                if refresh_repo {
                    let root = self.current_root.clone();
                    self.spawn_refresh_repo(root);
                }
                if start_ci_poll {
                    self.spawn_ci_poll();
                }
            }
            UiEvent::CiUpdated(st) => {
                self.ci_state = st;
                self.refresh_dynamic_labels();
            }
            UiEvent::ActionsLoaded(txt) => {
                set_text(self.act_output, &txt);
            }
            UiEvent::DashboardLoaded(txt) => {
                set_text(self.dash_output, &txt);
            }
            UiEvent::TreeLoaded(items) => {
                self.tree_items = items;
                unsafe {
                    SendMessageW(self.ign_tree_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
                    for it in &self.tree_items {
                        let icon = if it.is_dir { "[DIR] " } else { "      " };
                        let ign = if it.is_ignored { " [ignored]" } else { "" };
                        let line = format!(
                            "{icon}{:<36} {:>9}{ign}",
                            it.rel_path,
                            human_size(it.size_bytes)
                        );
                        let w = to_wide(&line);
                        SendMessageW(
                            self.ign_tree_list,
                            LB_ADDSTRING,
                            WPARAM(0),
                            LPARAM(w.as_ptr() as isize),
                        );
                    }
                }
            }
            UiEvent::GitIgnoreLoaded(content) => {
                set_text(self.ign_editor, &content.replace('\n', "\r\n"));
            }
        }
    }

    fn handle_sc_click(&mut self, idx: usize, click_x: i32) {
        let Some(row) = self.source_rows.get(idx).cloned() else {
            return;
        };
        let mut rc = RECT::default();
        unsafe {
            SendMessageW(
                self.sc_list,
                LB_GETITEMRECT,
                WPARAM(idx),
                LPARAM(&mut rc as *mut RECT as isize),
            );
        }
        match hit_test_row_click(&row, rc, click_x) {
            RowClickAction::ToggleHeader(is_staged) => {
                if is_staged {
                    self.staged_expanded = !self.staged_expanded;
                } else {
                    self.unstaged_expanded = !self.unstaged_expanded;
                }
                self.rebuild_source_list();
            }
            RowClickAction::SelectDiff(entry) => {
                self.spawn_load_diff(entry);
            }
            RowClickAction::Stage(path) => {
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = match stage_file(&root, &path) {
                        Ok(_) => format!(">> Staged: {path}"),
                        Err(e) => format!("Stage failed: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            RowClickAction::Unstage(path) => {
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = match unstage_file(&root, &path) {
                        Ok(_) => format!(">> Unstaged: {path}"),
                        Err(e) => format!("Unstage failed: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            RowClickAction::Discard(entry) => {
                self.confirm_and_discard(entry);
            }
            RowClickAction::None => {}
        }
    }

    fn confirm_and_discard(&self, entry: FileEntry) {
        let title = to_wide(self.i18n.t("confirm.discard.title"));
        let body = to_wide(&self.i18n.tf("confirm.discard.body", &[("path", &entry.path)]));
        let ans = unsafe {
            MessageBoxW(
                self.hwnd,
                PCWSTR::from_raw(body.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                MB_YESNO | MB_ICONWARNING,
            )
        };
        if ans != IDYES {
            return;
        }
        let root = self.current_root.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let is_untracked = entry.status == git::status::FileStatus::Untracked;
        thread::spawn(move || {
            let msg = match discard_file(&root, &entry.path, is_untracked) {
                Ok(_) => format!(">> Discarded: {}", entry.path),
                Err(e) => format!("Discard failed: {e}"),
            };
            Self::post_event(
                &tx,
                hwnd_raw,
                UiEvent::OpFinished {
                    refresh_repo: true,
                    start_ci_poll: false,
                    message: msg,
                },
            );
        });
    }

    fn handle_sc_rclick(&mut self, idx: usize) {
        let Some(SourceRow::File(entry)) = self.source_rows.get(idx).cloned() else {
            return;
        };
        let Some(act) = show_context_menu(self.hwnd, &entry, &self.i18n) else {
            return;
        };
        match act {
            ContextMenuAction::Stage => {
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = stage_file(&root, &entry.path)
                        .map(|_| format!(">> Staged: {}", entry.path))
                        .unwrap_or_else(|e| format!("Stage failed: {e}"));
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            ContextMenuAction::Unstage => {
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = unstage_file(&root, &entry.path)
                        .map(|_| format!(">> Unstaged: {}", entry.path))
                        .unwrap_or_else(|e| format!("Unstage failed: {e}"));
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            ContextMenuAction::Discard => self.confirm_and_discard(entry),
            ContextMenuAction::IgnorePath => self.spawn_append_gitignore(vec![entry.path]),
            ContextMenuAction::IgnoreExt => {
                if let Some(ext) = Path::new(&entry.path).extension().and_then(|e| e.to_str()) {
                    self.spawn_append_gitignore(vec![format!("*.{ext}")]);
                }
            }
            ContextMenuAction::OpenFile => {
                let _ = opener::open(self.current_root.join(&entry.path));
            }
            ContextMenuAction::RevealInExplorer => {
                let full = self.current_root.join(&entry.path);
                let _ = std::process::Command::new("explorer")
                    .arg(format!("/select,{}", full.display()))
                    .spawn();
            }
        }
    }

    fn spawn_append_gitignore(&self, patterns: Vec<String>) {
        let root = self.current_root.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let msg = match append_to_gitignore(&root, &patterns) {
                Ok(rep) => {
                    let mut s = format!(
                        ">> .gitignore updated (+{} rule(s), {} duplicate skipped).",
                        rep.added.len(),
                        rep.skipped_duplicates
                    );
                    if !rep.tracked_matches.is_empty() {
                        s.push_str(&format!(
                            " Note: {} matched file(s) are already tracked — use 'Untrack Ignored' to remove from Git.",
                            rep.tracked_matches.len()
                        ));
                    }
                    s
                }
                Err(e) => format!(".gitignore error: {e}"),
            };
            let content = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
            Self::post_event(&tx, hwnd_raw, UiEvent::GitIgnoreLoaded(content));
            Self::post_event(
                &tx,
                hwnd_raw,
                UiEvent::OpFinished {
                    refresh_repo: true,
                    start_ci_poll: false,
                    message: msg,
                },
            );
        });
    }

    fn handle_command(&mut self, id: i32, code: u32) {
        match id {
            ID_TAB_PUSH..=ID_TAB_IGNORE => {
                self.active_tab = (id - ID_TAB_PUSH) as usize;
                self.layout();
                if self.active_tab == 1 {
                    self.spawn_refresh_actions();
                } else if self.active_tab == 2 {
                    self.spawn_dashboard(false);
                } else if self.active_tab == 3 {
                    self.spawn_load_gitignore_and_tree();
                }
                unsafe {
                    let _ = InvalidateRect(self.hwnd, None, true);
                }
            }
            ID_LANG_COMBO if code == CBN_SELCHANGE => {
                let sel = unsafe { SendMessageW(self.lang_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 } as usize;
                if let Some(&lang) = Language::ALL.get(sel) {
                    self.i18n.set_language(lang);
                    self.cfg.language = Some(lang.code().to_owned());
                    self.cfg.save();
                    self.apply_i18n();
                }
            }
            ID_REPO_COMBO if code == CBN_SELCHANGE => {
                let txt = get_text(self.repo_combo);
                if Path::new(&txt).is_dir() {
                    self.spawn_refresh_repo(PathBuf::from(txt));
                }
            }
            ID_BTN_BROWSE => {
                if let Some(folder) = rfd::FileDialog::new()
                    .set_directory(&self.current_root)
                    .pick_folder()
                {
                    self.spawn_refresh_repo(folder);
                }
            }
            ID_BTN_REFRESH => {
                let txt = get_text(self.repo_combo);
                let dir = if Path::new(&txt).is_dir() {
                    PathBuf::from(txt)
                } else {
                    self.current_root.clone()
                };
                self.spawn_refresh_repo(dir);
            }
            ID_BTN_REMOTE_EDIT => {
                self.remote_edit_mode = true;
                if let Some(u) = self.health.remote_url() {
                    set_text(self.remote_edit_box, u);
                }
                self.layout();
            }
            ID_BTN_REMOTE_CANCEL => {
                self.remote_edit_mode = false;
                self.layout();
            }
            ID_BTN_REMOTE_COPY => {
                if let Some(u) = self.health.remote_url() {
                    copy_to_clipboard(self.hwnd, u);
                    self.append_log(&format!(">> Copied remote URL: {u}"));
                }
            }
            ID_BTN_REMOTE_SAVE => {
                let url = get_text(self.remote_edit_box);
                let root = self.current_root.clone();
                let ahead = self.ahead;
                let behind = self.behind;
                let dirty = self.parsed_status.staged_files.len() + self.parsed_status.unstaged_files.len();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                self.remote_edit_mode = false;
                self.layout();
                thread::spawn(move || {
                    let msg = match upsert_remote_url(&root, &url, ahead, behind, dirty) {
                        Ok(o) => format!(">> Remote origin updated: {} ({:?})", o.clean_url, o.health),
                        Err(e) => format!("Failed to update remote: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            ID_BTN_REMOTE_SAVEPUSH => {
                let url = get_text(self.remote_edit_box);
                let branch = get_text(self.branch_combo);
                let cmsg = get_text(self.commit_edit);
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                self.set_busy(true);
                self.remote_edit_mode = false;
                self.layout();
                thread::spawn(move || {
                    let emit = |s: &str| Self::post_event(&tx, hwnd_raw, UiEvent::LogLine(s.to_owned()));
                    let msg_opt = if cmsg.trim().is_empty() {
                        None
                    } else {
                        Some(cmsg.as_str())
                    };
                    match link_and_first_push(&root, &url, &branch, msg_opt, &emit) {
                        Ok(_) => Self::post_event(
                            &tx,
                            hwnd_raw,
                            UiEvent::OpFinished {
                                refresh_repo: true,
                                start_ci_poll: true,
                                message: "Link & First Push succeeded!".to_owned(),
                            },
                        ),
                        Err(e) => Self::post_event(
                            &tx,
                            hwnd_raw,
                            UiEvent::OpFinished {
                                refresh_repo: true,
                                start_ci_poll: false,
                                message: format!("Link & Push failed: {e}"),
                            },
                        ),
                    }
                });
            }
            ID_BTN_HEALTH_FIX => match &self.health {
                RepoHealthState::NotAGitRepo => {
                    let root = self.current_root.clone();
                    let tx = self.tx.clone();
                    let hwnd_raw = self.hwnd.0 as isize;
                    thread::spawn(move || {
                        let msg = run_git(&root, &["init"])
                            .map(|o| format!(">> git init: {}", o.trim()))
                            .unwrap_or_else(|e| format!("git init failed: {e}"));
                        Self::post_event(
                            &tx,
                            hwnd_raw,
                            UiEvent::OpFinished {
                                refresh_repo: true,
                                start_ci_poll: false,
                                message: msg,
                            },
                        );
                    });
                }
                RepoHealthState::NoRemoteLinked | RepoHealthState::RemoteNotFound { .. } => {
                    self.spawn_create_github_repo();
                }
                RepoHealthState::AuthRequired { .. } => {
                    let _ = auth::launch_gh_web_login();
                    self.append_log(">> Launched `gh auth login --web` in terminal.");
                }
                _ => {}
            },
            ID_BTN_HEALTH_FIX2 => match &self.health {
                RepoHealthState::NotAGitRepo => self.spawn_create_github_repo(),
                RepoHealthState::AuthRequired { .. } => {
                    self.active_tab = 1;
                    self.layout();
                }
                _ => {}
            },
            ID_BTN_ENV_INSTALL => {
                let missing_git = self.env_status.git_version.is_none();
                let missing_lfs = self.env_status.lfs_version.is_none();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let res = install_git_and_lfs(missing_git, missing_lfs, |stage| {
                        Self::post_event(&tx, hwnd_raw, UiEvent::InstallProgress(stage));
                    });
                    Self::post_event(&tx, hwnd_raw, UiEvent::InstallFinished(res));
                });
            }
            ID_BTN_LFS_TRACK => {
                let root = self.current_root.clone();
                let paths: Vec<String> = self
                    .parsed_status
                    .large_files
                    .iter()
                    .map(|(p, _)| p.clone())
                    .collect();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = match track_large_files_with_lfs(&root, &paths) {
                        Ok(lines) => lines.join("\n"),
                        Err(e) => format!("Git LFS track failed: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            ID_BTN_BRANCH_SWITCH => {
                let target = get_text(self.branch_combo);
                if target.trim().is_empty() {
                    return;
                }
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let t = target.trim();
                    let res = run_git(&root, &["checkout", t])
                        .or_else(|_| run_git(&root, &["checkout", "-b", t]));
                    let msg = match res {
                        Ok(_) => format!(">> Switched to branch '{t}'"),
                        Err(e) => format!("Branch switch failed: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            ID_BTN_DIFF_POPOUT => {
                let title = if self.diff_title.is_empty() {
                    "Diff".to_owned()
                } else {
                    self.diff_title.clone()
                };
                open_popout_diff_window(self.hwnd, &title, self.diff_lines.clone());
            }
            ID_BTN_SMART_SYNC => self.spawn_smart_sync(),
            ID_BTN_PULL => self.spawn_simple_git(&["pull", "--rebase", "--autostash"]),
            ID_BTN_FETCH => self.spawn_simple_git(&["fetch", "--all", "--prune"]),
            ID_BTN_STASH => self.spawn_simple_git(&["stash", "push", "-u"]),
            ID_BTN_STASH_POP => self.spawn_simple_git(&["stash", "pop"]),
            ID_BTN_UNDO => self.spawn_simple_git(&["reset", "--soft", "HEAD~1"]),
            ID_BTN_FORCE_PUSH => self.spawn_simple_git(&["push", "--force-with-lease"]),
            ID_BTN_OPEN_IGN => {
                self.active_tab = 3;
                self.layout();
                self.spawn_load_gitignore_and_tree();
            }
            ID_ACT_SAVE_PAT => {
                let tok = get_text(self.act_token_edit);
                match auth::save_pat(&tok) {
                    Ok(_) => {
                        set_text(self.act_token_edit, "");
                        self.append_log(">> GitHub PAT saved securely to Windows Credential Manager.");
                        self.spawn_refresh_actions();
                    }
                    Err(e) => self.append_log(&format!("Failed to save PAT: {e}")),
                }
            }
            ID_ACT_CLEAR_PAT => {
                let _ = auth::clear_pat();
                self.append_log(">> Cleared stored GitHub PAT from Windows Credential Manager.");
            }
            ID_ACT_REFRESH => self.spawn_refresh_actions(),
            ID_ACT_OPEN_WEB => {
                if let Some(or) = &self.owner_repo {
                    let _ = opener::open(format!("https://github.com/{or}/actions"));
                }
            }
            ID_DASH_SCAN => self.spawn_dashboard(false),
            ID_DASH_FETCH_ALL => self.spawn_dashboard(true),
            ID_IGN_BROWSE_FILES => {
                if let Some(files) = rfd::FileDialog::new()
                    .set_directory(&self.current_root)
                    .pick_files()
                {
                    let mut pats = Vec::new();
                    for f in files {
                        match to_gitignore_pattern(&self.current_root, &f, false) {
                            Ok(p) => pats.push(p),
                            Err(e) => self.append_log(&e.to_string()),
                        }
                    }
                    if !pats.is_empty() {
                        self.spawn_append_gitignore(pats);
                    }
                }
            }
            ID_IGN_BROWSE_FOLDER => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_directory(&self.current_root)
                    .pick_folder()
                {
                    match to_gitignore_pattern(&self.current_root, &dir, true) {
                        Ok(p) => self.spawn_append_gitignore(vec![p]),
                        Err(e) => self.append_log(&e.to_string()),
                    }
                }
            }
            ID_IGN_REFRESH_TREE | ID_IGN_SHOW_IGNORED | ID_IGN_RELOAD => {
                self.spawn_load_gitignore_and_tree();
            }
            ID_IGN_ADD_PATH => {
                let sel = unsafe { SendMessageW(self.ign_tree_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 } as usize;
                if let Some(it) = self.tree_items.get(sel) {
                    self.spawn_append_gitignore(vec![it.rel_path.clone()]);
                }
            }
            ID_IGN_ADD_EXT => {
                let sel = unsafe { SendMessageW(self.ign_tree_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 } as usize;
                if let Some(it) = self.tree_items.get(sel) {
                    if let Some(ext) = Path::new(&it.rel_path).extension().and_then(|e| e.to_str()) {
                        self.spawn_append_gitignore(vec![format!("*.{ext}")]);
                    }
                }
            }
            ID_IGN_TPL_BASE..=1095 => {
                let (_, body) = template_body((id - ID_IGN_TPL_BASE) as usize);
                let lines: Vec<String> = body
                    .lines()
                    .map(|l| l.trim().to_owned())
                    .filter(|l| !l.is_empty())
                    .collect();
                self.spawn_append_gitignore(lines);
            }
            ID_IGN_SAVE => {
                let raw = get_text(self.ign_editor).replace("\r\n", "\n");
                let path = self.current_root.join(".gitignore");
                let _ = std::fs::write(&path, raw);
                self.append_log(">> Saved .gitignore");
                let root = self.current_root.clone();
                self.spawn_refresh_repo(root);
                self.spawn_load_gitignore_and_tree();
            }
            ID_IGN_UNTRACK => {
                let root = self.current_root.clone();
                let tx = self.tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                thread::spawn(move || {
                    let msg = match check_and_untrack_cached(&root) {
                        Ok(n) => format!(">> Untracked {n} ignored file(s) from Git index (local files kept)."),
                        Err(e) => format!("Untrack failed: {e}"),
                    };
                    Self::post_event(
                        &tx,
                        hwnd_raw,
                        UiEvent::OpFinished {
                            refresh_repo: true,
                            start_ci_poll: false,
                            message: msg,
                        },
                    );
                });
            }
            _ => {}
        }
    }

    fn spawn_create_github_repo(&mut self) {
        let root = self.current_root.clone();
        let is_priv = unsafe { SendMessageW(self.chk_private, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0 };
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "new-repo".to_owned());
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        self.set_busy(true);
        thread::spawn(move || {
            if !root.join(".git").exists() {
                let _ = run_git(&root, &["init"]);
                let _ = run_git(&root, &["add", "."]);
                let _ = run_git(&root, &["commit", "-m", "first commit"]);
            }
            let msg = match create_github_repo(&root, &name, is_priv) {
                Ok(out) => format!(">> Created GitHub repo '{name}': {out}"),
                Err(e) => format!("gh repo create failed: {e}"),
            };
            Self::post_event(
                &tx,
                hwnd_raw,
                UiEvent::OpFinished {
                    refresh_repo: true,
                    start_ci_poll: false,
                    message: msg,
                },
            );
        });
    }

    fn spawn_simple_git(&mut self, args: &[&'static str]) {
        self.set_busy(true);
        let root = self.current_root.clone();
        let args_owned: Vec<&'static str> = args.to_vec();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let msg = match run_git(&root, &args_owned) {
                Ok(out) => format!(">> git {} -> OK\n{}", args_owned.join(" "), out.trim()),
                Err(e) => format!("git {} failed: {e}", args_owned.join(" ")),
            };
            Self::post_event(
                &tx,
                hwnd_raw,
                UiEvent::OpFinished {
                    refresh_repo: true,
                    start_ci_poll: false,
                    message: msg,
                },
            );
        });
    }

    fn spawn_refresh_actions(&self) {
        let Some(or) = self.owner_repo.clone() else {
            set_text(self.act_output, "No GitHub remote URL detected for this repository.");
            return;
        };
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let tok = auth::resolve_github_token();
            let txt = query_workflow_runs_text(&or, tok.as_deref());
            Self::post_event(&tx, hwnd_raw, UiEvent::ActionsLoaded(txt));
        });
    }

    fn spawn_dashboard(&self, fetch_all: bool) {
        let repos = self.cfg.recent_repos.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let mut lines = Vec::new();
            for r in repos {
                let p = PathBuf::from(&r);
                if fetch_all {
                    let _ = run_git(&p, &["fetch", "--all", "--prune"]);
                }
                let br = run_git(&p, &["rev-parse", "--abbrev-ref", "HEAD"])
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_else(|_| "?".to_owned());
                let dirty = query_status(&p)
                    .map(|s| s.staged_files.len() + s.unstaged_files.len())
                    .unwrap_or(0);
                lines.push(format!("[{br:<14}]  Dirty: {dirty:<3}  |  {r}"));
            }
            if lines.is_empty() {
                lines.push("No recent repositories recorded yet.".to_owned());
            }
            Self::post_event(&tx, hwnd_raw, UiEvent::DashboardLoaded(lines.join("\r\n")));
        });
    }
}

/// Subclass for the Source Control ListBox to capture left-click micro-buttons & right-click context menu.
unsafe extern "system" fn sc_list_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let parent = HWND(ref_data as *mut _);
    match msg {
        WM_LBUTTONDOWN => {
            let hit = SendMessageW(hwnd, LB_ITEMFROMPOINT, WPARAM(0), lparam).0 as u32;
            let outside = (hit >> 16) != 0;
            let idx = (hit & 0xFFFF) as usize;
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            if !outside {
                SendMessageW(hwnd, LB_SETCURSEL, WPARAM(idx), LPARAM(0));
                let _ = PostMessageW(parent, WM_SC_ROW_CLICK, WPARAM(idx), LPARAM(x as isize));
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_RBUTTONUP => {
            let hit = SendMessageW(hwnd, LB_ITEMFROMPOINT, WPARAM(0), lparam).0 as u32;
            let outside = (hit >> 16) != 0;
            let idx = (hit & 0xFFFF) as usize;
            if !outside {
                SendMessageW(hwnd, LB_SETCURSEL, WPARAM(idx), LPARAM(0));
                let _ = PostMessageW(parent, WM_SC_ROW_RCLICK, WPARAM(idx), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

unsafe fn mk_ctrl(
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    id: i32,
    font: HFONT,
) -> HWND {
    let tw = to_wide(text);
    let hwnd = CreateWindowExW(
        ex,
        class,
        PCWSTR::from_raw(tw.as_ptr()),
        WS_CHILD | WS_VISIBLE | style,
        0,
        0,
        10,
        10,
        parent,
        HMENU(id as isize as *mut _),
        hinst,
        None,
    )
    .unwrap_or_default();
    SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    hwnd
}

fn create_fonts(dpi: u32) -> (HFONT, HFONT, HFONT) {
    let sc = |dip: i32| -(((dip as f32) * (dpi as f32) / 96.0).round() as i32);
    unsafe {
        let mk = |sz: i32, weight: i32, face: PCWSTR| {
            CreateFontW(
                sz,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                DEFAULT_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                face,
            )
        };
        (
            mk(sc(14), 400, w!("Segoe UI")),
            mk(sc(14), 600, w!("Segoe UI")),
            mk(sc(13), 400, w!("Cascadia Mono")),
        )
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_SIZE => {
            st.layout();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            st.dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
            let suggested = *(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            st.layout();
            LRESULT(0)
        }
        WM_UI_EVENT => {
            while let Ok(ev) = st.rx.try_recv() {
                st.handle_ui_event(ev);
            }
            LRESULT(0)
        }
        WM_SC_ROW_CLICK => {
            st.handle_sc_click(wparam.0, lparam.0 as i32);
            LRESULT(0)
        }
        WM_SC_ROW_RCLICK => {
            st.handle_sc_rclick(wparam.0);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_ACTIONS_POLL && st.active_tab == 1 {
                let checked = SendMessageW(st.chk_act_poll, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                if checked {
                    st.spawn_refresh_actions();
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            st.handle_command(id, code);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(COL_TEXT));
            SetBkColor(hdc, COLORREF(COL_BG));
            LRESULT(st.br_bg.0 as isize)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(COL_TEXT));
            SetBkColor(hdc, COLORREF(COL_SURFACE));
            LRESULT(st.br_surface.0 as isize)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let cid = dis.CtlID as i32;
            if cid == ID_SC_LIST {
                let idx = dis.itemID as usize;
                if let Some(row) = st.source_rows.get(idx) {
                    draw_source_row(dis, row, &st.i18n, st.font_ui, st.font_bold);
                }
                return LRESULT(1);
            }
            if cid == ID_DIFF_LIST {
                let idx = dis.itemID as usize;
                if let Some(line) = st.diff_lines.get(idx) {
                    draw_diff_line(dis, line, st.font_mono);
                }
                return LRESULT(1);
            }
            let style = match cid {
                ID_TAB_PUSH..=ID_TAB_IGNORE => {
                    if (cid - ID_TAB_PUSH) as usize == st.active_tab {
                        BtnStyle::ActiveTab
                    } else {
                        BtnStyle::InactiveTab
                    }
                }
                ID_BTN_SMART_SYNC => {
                    if st.is_conflict_risk() {
                        BtnStyle::WarningOrange
                    } else {
                        BtnStyle::Accent
                    }
                }
                ID_BTN_REMOTE_SAVEPUSH | ID_BTN_ENV_INSTALL | ID_BTN_LFS_TRACK | ID_IGN_SAVE => {
                    BtnStyle::Accent
                }
                ID_BTN_FORCE_PUSH | ID_BTN_UNDO => BtnStyle::Danger,
                _ => BtnStyle::Standard,
            };
            draw_fluent_owner_button(dis, style, st.font_ui);
            LRESULT(1)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr);
            let _ = DeleteObject(boxed.font_ui);
            let _ = DeleteObject(boxed.font_bold);
            let _ = DeleteObject(boxed.font_mono);
            let _ = DeleteObject(boxed.br_bg);
            let _ = DeleteObject(boxed.br_surface);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmod = GetModuleHandleW(None).unwrap_or_default();
        let hinst: HINSTANCE = hmod.into();
        let icon = LoadIconW(hinst, PCWSTR(1 as *const u16)).unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hIcon: icon,
            hIconSm: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(COL_BG)),
            lpszClassName: w!("GitPushGuiV2Main"),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let cfg = AppConfig::load();
        let i18n = I18n::new(cfg.language.as_deref());
        let title_w = to_wide(i18n.t("app.title"));

        let mut wr = RECT {
            left: 0,
            top: 0,
            right: 1180,
            bottom: 800,
        };
        let _ = AdjustWindowRectExForDpi(&mut wr, WS_OVERLAPPEDWINDOW, false, WS_EX_WINDOWEDGE, 96);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_WINDOWEDGE,
            w!("GitPushGuiV2Main"),
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            80,
            40,
            wr.right - wr.left,
            wr.bottom - wr.top,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        enable_dark_titlebar(hwnd);
        if !icon.is_invalid() {
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
        }

        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut wr_dpi = RECT {
            left: 0,
            top: 0,
            right: ((1180.0 * dpi as f32) / 96.0).round() as i32,
            bottom: ((800.0 * dpi as f32) / 96.0).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(&mut wr_dpi, WS_OVERLAPPEDWINDOW, false, WS_EX_WINDOWEDGE, dpi);
        let _ = SetWindowPos(
            hwnd,
            None,
            60,
            30,
            wr_dpi.right - wr_dpi.left,
            wr_dpi.bottom - wr_dpi.top,
            SWP_NOZORDER,
        );

        let (font_ui, font_bold, font_mono) = create_fonts(dpi);
        let br_bg = CreateSolidBrush(COLORREF(COL_BG));
        let br_surface = CreateSolidBrush(COLORREF(COL_SURFACE));

        let btn = |id: i32| {
            mk_ctrl(
                hwnd,
                hinst,
                w!("BUTTON"),
                "",
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                Default::default(),
                id,
                font_ui,
            )
        };
        let lbl = |text: &str, f: HFONT| {
            mk_ctrl(hwnd, hinst, w!("STATIC"), text, Default::default(), Default::default(), 0, f)
        };
        let chk = |id: i32| {
            mk_ctrl(
                hwnd,
                hinst,
                w!("BUTTON"),
                "",
                WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                Default::default(),
                id,
                font_ui,
            )
        };
        let edit_single = |id: i32, extra: u32| {
            mk_ctrl(
                hwnd,
                hinst,
                w!("EDIT"),
                "",
                WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | extra),
                Default::default(),
                id,
                font_ui,
            )
        };
        let edit_multi = |id: i32, ro: bool| {
            let mut st = ES_MULTILINE | ES_AUTOVSCROLL | ES_AUTOHSCROLL;
            if ro {
                st |= ES_READONLY;
            }
            mk_ctrl(
                hwnd,
                hinst,
                w!("EDIT"),
                "",
                WS_BORDER | WS_VSCROLL | WS_HSCROLL | WINDOW_STYLE(st as u32),
                Default::default(),
                id,
                font_mono,
            )
        };

        let tab_btns = [btn(ID_TAB_PUSH), btn(ID_TAB_ACTIONS), btn(ID_TAB_DASH), btn(ID_TAB_IGNORE)];
        let lang_combo = mk_ctrl(
            hwnd,
            hinst,
            w!("COMBOBOX"),
            "",
            WS_TABSTOP | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            Default::default(),
            ID_LANG_COMBO,
            font_ui,
        );
        for (idx, lang) in Language::ALL.iter().enumerate() {
            let w = to_wide(lang.display_name());
            SendMessageW(lang_combo, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
            if *lang == i18n.language() {
                SendMessageW(lang_combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
            }
        }

        let repo_combo = mk_ctrl(
            hwnd,
            hinst,
            w!("COMBOBOX"),
            "",
            WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWN as u32),
            Default::default(),
            ID_REPO_COMBO,
            font_ui,
        );
        let branch_combo = mk_ctrl(
            hwnd,
            hinst,
            w!("COMBOBOX"),
            "",
            WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWN as u32),
            Default::default(),
            ID_BRANCH_COMBO,
            font_ui,
        );

        let sc_list = mk_ctrl(
            hwnd,
            hinst,
            w!("LISTBOX"),
            "",
            WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE((LBS_OWNERDRAWFIXED | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32),
            Default::default(),
            ID_SC_LIST,
            font_ui,
        );
        let row_h = ((26.0 * dpi as f32) / 96.0).round() as isize;
        SendMessageW(sc_list, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(row_h));
        let _ = SetWindowSubclass(sc_list, Some(sc_list_subclass), 1, hwnd.0 as usize);

        let diff_list = mk_ctrl(
            hwnd,
            hinst,
            w!("LISTBOX"),
            "",
            WS_BORDER
                | WS_VSCROLL
                | WS_HSCROLL
                | WINDOW_STYLE((LBS_OWNERDRAWFIXED | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32),
            Default::default(),
            ID_DIFF_LIST,
            font_mono,
        );
        let diff_h = ((20.0 * dpi as f32) / 96.0).round() as isize;
        SendMessageW(diff_list, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(diff_h));

        let ign_tree_list = mk_ctrl(
            hwnd,
            hinst,
            w!("LISTBOX"),
            "",
            WS_BORDER | WS_VSCROLL | WS_HSCROLL | WINDOW_STYLE((LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32),
            Default::default(),
            ID_IGN_TREE_LIST,
            font_mono,
        );

        let ign_tpl_btns = [
            btn(ID_IGN_TPL_BASE),
            btn(ID_IGN_TPL_BASE + 1),
            btn(ID_IGN_TPL_BASE + 2),
            btn(ID_IGN_TPL_BASE + 3),
            btn(ID_IGN_TPL_BASE + 4),
            btn(ID_IGN_TPL_BASE + 5),
        ];
        for (i, &b) in ign_tpl_btns.iter().enumerate() {
            set_text(b, template_body(i).0);
        }

        let chk_private = chk(ID_CHK_PRIVATE);
        let chk_push_tag = chk(ID_CHK_PUSH_TAG);
        let chk_auto_ign = chk(ID_CHK_AUTO_IGN);
        SendMessageW(chk_private, BM_SETCHECK, WPARAM(usize::from(cfg.default_private_repo)), LPARAM(0));
        SendMessageW(chk_push_tag, BM_SETCHECK, WPARAM(usize::from(cfg.push_tags)), LPARAM(0));
        SendMessageW(chk_auto_ign, BM_SETCHECK, WPARAM(usize::from(cfg.auto_apply_gitignore)), LPARAM(0));

        let btn_ign_add_path = btn(ID_IGN_ADD_PATH);
        let btn_ign_add_ext = btn(ID_IGN_ADD_EXT);
        set_text(btn_ign_add_path, "+ Ignore Path");
        set_text(btn_ign_add_ext, "+ Ignore *.ext");

        let (tx, rx) = mpsc::channel();
        let initial_dir = std::env::args()
            .nth(1)
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| cfg.recent_repos.first().map(PathBuf::from).filter(|p| p.is_dir()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let mut state = Box::new(AppState {
            hwnd,
            dpi,
            tx,
            rx,
            cfg,
            i18n,
            active_tab: 0,
            busy: false,
            env_status: GitEnvStatus {
                git_version: Some(String::new()),
                lfs_version: Some(String::new()),
                winget_available: false,
            },
            env_banner_msg: String::new(),
            current_root: initial_dir.clone(),
            current_branch: "main".to_owned(),
            ahead: 0,
            behind: 0,
            stash_count: 0,
            health: RepoHealthState::NoRemoteLinked,
            owner_repo: None,
            remote_edit_mode: false,
            ci_state: CiPollState::Idle,
            parsed_status: ParsedStatus::default(),
            staged_expanded: true,
            unstaged_expanded: true,
            source_rows: Vec::new(),
            diff_title: String::new(),
            diff_lines: parse_diff("@@ Select a file in Source Control to inspect its diff @@"),
            tree_items: Vec::new(),
            font_ui,
            font_bold,
            font_mono,
            br_bg,
            br_surface,
            tab_btns,
            lang_combo,
            lbl_repo: lbl("", font_bold),
            repo_combo,
            btn_browse: btn(ID_BTN_BROWSE),
            btn_refresh: btn(ID_BTN_REFRESH),
            lbl_remote: lbl("", font_bold),
            lbl_remote_view: lbl("", font_ui),
            remote_edit_box: edit_single(ID_REMOTE_EDIT_BOX, 0),
            btn_remote_edit: btn(ID_BTN_REMOTE_EDIT),
            btn_remote_copy: btn(ID_BTN_REMOTE_COPY),
            btn_remote_save: btn(ID_BTN_REMOTE_SAVE),
            btn_remote_savepush: btn(ID_BTN_REMOTE_SAVEPUSH),
            btn_remote_cancel: btn(ID_BTN_REMOTE_CANCEL),
            chk_private,
            btn_health_fix: btn(ID_BTN_HEALTH_FIX),
            btn_health_fix2: btn(ID_BTN_HEALTH_FIX2),
            lbl_env_banner: lbl("", font_bold),
            btn_env_install: btn(ID_BTN_ENV_INSTALL),
            lbl_lfs_banner: lbl("", font_bold),
            btn_lfs_track: btn(ID_BTN_LFS_TRACK),
            lbl_branch: lbl("", font_bold),
            branch_combo,
            btn_branch_switch: btn(ID_BTN_BRANCH_SWITCH),
            lbl_summary: lbl("", font_ui),
            lbl_ci_badge: lbl("", font_bold),
            lbl_sc_title: lbl("", font_bold),
            sc_list,
            lbl_diff_title: lbl("", font_bold),
            btn_diff_popout: btn(ID_BTN_DIFF_POPOUT),
            diff_list,
            lbl_commit: lbl("", font_bold),
            commit_edit: edit_single(ID_COMMIT_EDIT, 0),
            lbl_tag: lbl("", font_bold),
            tag_edit: edit_single(ID_TAG_EDIT, 0),
            chk_push_tag,
            chk_auto_ign,
            btn_smart_sync: btn(ID_BTN_SMART_SYNC),
            btn_pull: btn(ID_BTN_PULL),
            btn_fetch: btn(ID_BTN_FETCH),
            btn_stash: btn(ID_BTN_STASH),
            btn_stash_pop: btn(ID_BTN_STASH_POP),
            btn_undo: btn(ID_BTN_UNDO),
            btn_force_push: btn(ID_BTN_FORCE_PUSH),
            btn_open_ign: btn(ID_BTN_OPEN_IGN),
            lbl_log: lbl("", font_bold),
            log_edit: edit_multi(ID_LOG_EDIT, true),
            lbl_act_repo: lbl("", font_bold),
            lbl_act_token: lbl("", font_bold),
            act_token_edit: edit_single(ID_ACT_TOKEN_EDIT, ES_PASSWORD as u32),
            btn_act_save_pat: btn(ID_ACT_SAVE_PAT),
            btn_act_clear_pat: btn(ID_ACT_CLEAR_PAT),
            btn_act_refresh: btn(ID_ACT_REFRESH),
            btn_act_open_web: btn(ID_ACT_OPEN_WEB),
            chk_act_poll: chk(ID_ACT_AUTO_POLL),
            act_output: edit_multi(ID_ACT_OUTPUT, true),
            btn_dash_scan: btn(ID_DASH_SCAN),
            btn_dash_fetch_all: btn(ID_DASH_FETCH_ALL),
            dash_output: edit_multi(ID_DASH_OUTPUT, true),
            btn_ign_browse_files: btn(ID_IGN_BROWSE_FILES),
            btn_ign_browse_folder: btn(ID_IGN_BROWSE_FOLDER),
            btn_ign_refresh_tree: btn(ID_IGN_REFRESH_TREE),
            chk_ign_show_ignored: chk(ID_IGN_SHOW_IGNORED),
            ign_tree_list,
            btn_ign_add_path,
            btn_ign_add_ext,
            lbl_ign_tpl: lbl("", font_bold),
            ign_tpl_btns,
            ign_editor: edit_multi(ID_IGN_EDITOR, false),
            btn_ign_save: btn(ID_IGN_SAVE),
            btn_ign_untrack: btn(ID_IGN_UNTRACK),
            btn_ign_reload: btn(ID_IGN_RELOAD),
        });

        state.apply_i18n();
        state.populate_diff_list(
            String::new(),
            parse_diff("@@ Select a file in Source Control to inspect its syntax-highlighted diff @@"),
        );
        state.layout();
        state.spawn_env_check();
        state.spawn_refresh_repo(initial_dir);

        let _ = SetTimer(hwnd, TIMER_ACTIONS_POLL, 15_000, None);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
