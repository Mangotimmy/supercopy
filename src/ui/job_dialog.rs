//! Job management dialog (FastCopy JobMng parity).
//!
//! Allows registering, modifying, deleting, and loading named copy/sync jobs,
//! as well as registering them in Windows Task Scheduler (`schtasks.exe`).

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use windows::core::PCWSTR;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, SetBkColor, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS,
    FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;
use crate::platform::jobs::{
    delete_task_scheduler, list_registered_tasks, load_jobs, normalize_start_time,
    register_task_scheduler, save_jobs, scheduled_task_name, JobDefinition,
};
use crate::ui::i18n::{fill_template, t};
use crate::ui::theme::{self, draw_fluent_button, ColorToken};

const ID_JOB_LIST: i32 = 2001;
const ID_JOB_NAME: i32 = 2002;
const ID_JOB_SOURCE: i32 = 2003;
const ID_JOB_DEST: i32 = 2004;
const ID_JOB_MODE: i32 = 2005;
const ID_JOB_TIME: i32 = 2006;
const ID_JOB_ALLOW_SYNC_DELETE: i32 = 2007;
const ID_BTN_SAVE: i32 = 2010;
const ID_BTN_LOAD: i32 = 2011;
const ID_BTN_DELETE: i32 = 2012;
const ID_BTN_SCHED: i32 = 2013;
const ID_BTN_CLOSE: i32 = 2014;
const ID_BTN_SRC_FILE: i32 = 2020;
const ID_BTN_SRC_DIR: i32 = 2021;
const ID_BTN_DEST_DIR: i32 = 2022;
const ID_BTN_SRC_REMOTE: i32 = 2023;
const ID_BTN_DEST_REMOTE: i32 = 2024;
/// Scheduled tasks section (list of registered `SuperCopy_*` tasks + add/remove).
const ID_SCHED_LIST: i32 = 2030;
const ID_BTN_SCHED_ADD: i32 = 2031;
const ID_BTN_SCHED_REMOVE: i32 = 2032;
const ID_SCHED_HINT: i32 = 2033;
const ID_BTN_TIME_DOWN: i32 = 2034;
const ID_BTN_TIME_UP: i32 = 2035;
const MSG_SCHED_DONE: u32 = WM_APP + 40;

struct SchedulerAsyncResult {
    tasks: Result<Vec<String>, String>,
    status_message: Option<String>,
}

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        (((color.rgb >> 16) & 0xFF) as u32)
            | (((color.rgb >> 8) & 0xFF) as u32) << 8
            | ((color.rgb & 0xFF) as u32) << 16,
    )
}

fn create_font(dpi: u32, size_dip: i32, weight: i32) -> HFONT {
    let family = to_wide("Segoe UI");
    let height = -(size_dip * dpi as i32 / 96);
    unsafe {
        CreateFontW(
            height,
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
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            PCWSTR::from_raw(family.as_ptr()),
        )
    }
}

struct JobDialogState {
    jobs: Vec<JobDefinition>,
    selected_idx: i32,
    loaded_job: Option<JobDefinition>,
    is_dark: bool,
    dpi: u32,
    hwnd: HWND,
    list_box: HWND,
    name_edit: HWND,
    source_edit: HWND,
    dest_edit: HWND,
    mode_combo: HWND,
    time_edit: HWND,
    time_hint_label: HWND,
    allow_sync_delete_chk: HWND,
    status_label: HWND,
    /// Windows Task Scheduler task names (`SuperCopy_*`) currently registered.
    scheduled_tasks: Vec<String>,
    /// Query error when Task Scheduler cannot be accessed.
    scheduler_error: Option<String>,
    sched_busy: bool,
    sched_alive: Arc<AtomicBool>,
    sched_pending: Arc<Mutex<Option<SchedulerAsyncResult>>>,
    sched_title: HWND,
    sched_list: HWND,
    sched_add: HWND,
    sched_remove: HWND,
    sched_hint: HWND,
    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    sunken_brush: HBRUSH,
    border_brush: HBRUSH,
    accent_brush: HBRUSH,
    font: HFONT,
    bold_font: HFONT,
    canvas_color: COLORREF,
    sunken_color: COLORREF,
    text_primary: COLORREF,
    text_secondary: COLORREF,
    accent_color: COLORREF,
}

impl Drop for JobDialogState {
    fn drop(&mut self) {
        self.sched_alive.store(false, Ordering::Release);
        unsafe {
            if !self.canvas_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.canvas_brush.0));
            }
            if !self.surface_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.surface_brush.0));
            }
            if !self.sunken_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.sunken_brush.0));
            }
            if !self.border_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.border_brush.0));
            }
            if !self.accent_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.accent_brush.0));
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.bold_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bold_font.0));
            }
        }
    }
}

pub struct JobDialogResult {
    pub loaded_job: Option<JobDefinition>,
}

/// The scheduled-tasks UI is a section inside this Job Manager dialog (see `init_controls`), not
/// a separate window, so `JobMng > Scheduler` opens the Job Manager. Kept for the existing caller.
pub const SCHEDULER_UI_AVAILABLE: bool = false;

/// Opens the in-app Scheduled Tasks UI when this build has one.
///
/// Returns false because the scheduled-tasks section lives in the Job Manager dialog; the caller
/// opens that dialog instead.
pub fn show_scheduler_ui(parent: HWND, is_dark: bool, parent_dpi: u32) -> bool {
    let _ = (parent, is_dark, parent_dpi);
    SCHEDULER_UI_AVAILABLE
}

pub fn show_job_dialog(
    parent: HWND,
    initial_source: &str,
    initial_dest: &str,
    initial_mode: &str,
    is_dark: bool,
    parent_dpi: u32,
) -> JobDialogResult {
    let jobs = load_jobs();
    let sched_alive = Arc::new(AtomicBool::new(true));
    let sched_pending = Arc::new(Mutex::new(None));
    let dpi = if parent_dpi != 0 { parent_dpi } else { 96 };

    let pal = if is_dark {
        theme::make_dark_palette()
    } else {
        theme::make_light_palette()
    };

    let canvas_color = to_color_ref(pal.colors[ColorToken::Canvas as usize]);
    let surface_color = to_color_ref(pal.colors[ColorToken::Surface as usize]);
    let sunken_color = to_color_ref(pal.colors[ColorToken::SurfaceSunken as usize]);
    let text_primary = to_color_ref(pal.colors[ColorToken::TextPrimary as usize]);
    let border_color = to_color_ref(pal.colors[ColorToken::BorderSubtle as usize]);
    let accent_color = to_color_ref(pal.colors[ColorToken::Accent as usize]);
    let text_secondary = to_color_ref(pal.colors[ColorToken::TextSecondary as usize]);

    let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
    let surface_brush = unsafe { CreateSolidBrush(surface_color) };
    let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };
    let border_brush = unsafe { CreateSolidBrush(border_color) };
    let accent_brush = unsafe { CreateSolidBrush(accent_color) };

    let font = create_font(dpi, 13, FW_NORMAL.0 as i32);
    let bold_font = create_font(dpi, 13, FW_SEMIBOLD.0 as i32);

    let mut state = Box::new(JobDialogState {
        jobs,
        selected_idx: -1,
        loaded_job: None,
        is_dark,
        dpi,
        hwnd: HWND::default(),
        list_box: HWND::default(),
        name_edit: HWND::default(),
        source_edit: HWND::default(),
        dest_edit: HWND::default(),
        mode_combo: HWND::default(),
        time_edit: HWND::default(),
        time_hint_label: HWND::default(),
        allow_sync_delete_chk: HWND::default(),
        status_label: HWND::default(),
        scheduled_tasks: Vec::new(),
        scheduler_error: None,
        sched_busy: true,
        sched_alive,
        sched_pending,
        sched_title: HWND::default(),
        sched_list: HWND::default(),
        sched_add: HWND::default(),
        sched_remove: HWND::default(),
        sched_hint: HWND::default(),
        canvas_brush,
        surface_brush,
        sunken_brush,
        border_brush,
        accent_brush,
        font,
        bold_font,
        canvas_color,
        sunken_color,
        text_primary,
        text_secondary,
        accent_color,
    });

    let state_ptr = &mut *state as *mut JobDialogState;
    crate::ui::fluent_dialog::run_fluent_modal(
        parent,
        t("job.title"),
        660,
        620,
        is_dark,
        dpi,
        |hwnd, _theme| unsafe {
            (*state_ptr).hwnd = hwnd;
            init_controls(&mut *state_ptr, initial_source, initial_dest, initial_mode);
            start_scheduler_work(&mut *state_ptr, None, || SchedulerAsyncResult {
                tasks: list_registered_tasks(),
                status_message: None,
            });
        },
        |hwnd, msg, wparam, lparam, _theme| {
            if msg == WM_GETOBJECT {
                return None;
            }
            Some(unsafe { handle_job_dlg_msg(state_ptr, hwnd, msg, wparam, lparam) })
        },
    );

    JobDialogResult {
        loaded_job: state.loaded_job.clone(),
    }
}

unsafe fn init_controls(
    state: &mut JobDialogState,
    initial_source: &str,
    initial_dest: &str,
    initial_mode: &str,
) {
    let hwnd = state.hwnd;
    let dpi = state.dpi;
    let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null()).unwrap_or_default();

    let create_ctrl = |cls: &str, txt: &str, style: u32, x_dip: i32, y_dip: i32, w_dip: i32, h_dip: i32, id: i32| -> HWND {
        let c_cls = to_wide(cls);
        let c_txt = to_wide(txt);
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(c_cls.as_ptr()),
            PCWSTR::from_raw(c_txt.as_ptr()),
            WINDOW_STYLE(style | WS_CHILD.0 | WS_VISIBLE.0),
            px(x_dip),
            px(y_dip),
            px(w_dip),
            px(h_dip),
            Some(&hwnd),
            Some(&HMENU(id as usize as *mut core::ffi::c_void)),
            inst,
            None,
        ).unwrap_or_default();
        if !h.is_invalid() {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(state.font.0 as usize), LPARAM(1));
        }
        h
    };

    // Left column: Fluent Owner-Drawn Jobs Card List (no harsh WS_BORDER)
    let reg_lbl = create_ctrl("STATIC", t("job.registered"), 0, 22, 16, 196, 20, 0);
    let _ = SendMessageW(reg_lbl, WM_SETFONT, WPARAM(state.bold_font.0 as usize), LPARAM(1));

    state.list_box = create_ctrl(
        "LISTBOX",
        "",
        WS_VSCROLL.0
            | (LBS_NOTIFY as u32)
            | (LBS_OWNERDRAWFIXED as u32)
            | (LBS_HASSTRINGS as u32)
            | (LBS_NOINTEGRALHEIGHT as u32)
            | WS_TABSTOP.0,
        20,
        40,
        198,
        384,
        ID_JOB_LIST,
    );
    let _ = SendMessageW(state.list_box, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(px(40) as isize));
    crate::ui::accessibility::label_control(state.list_box, t("job.registered"), "");

    // Right column: Form fields
    create_ctrl("STATIC", t("job.name"), 0, 240, 42, 85, 20, 0);
    state.name_edit = create_ctrl("EDIT", "MyJob", WS_BORDER.0 | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0, 330, 38, 300, 26, ID_JOB_NAME);
    crate::ui::accessibility::label_control(state.name_edit, t("job.name"), "");

    // Windows 11 Fluent rounded corners
    {
        let pref: u32 = 2; // DWMWCP_ROUND
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(33),
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    create_ctrl("STATIC", t("job.source"), 0, 240, 78, 85, 20, 0);
    state.source_edit = create_ctrl("EDIT", initial_source, WS_BORDER.0 | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0, 330, 74, 134, 26, ID_JOB_SOURCE);
    crate::ui::accessibility::label_control(state.source_edit, t("job.source"), "");
    create_ctrl("BUTTON", t("job.browse_file"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 468, 74, 52, 26, ID_BTN_SRC_FILE);
    create_ctrl("BUTTON", t("job.browse_folder"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 524, 74, 52, 26, ID_BTN_SRC_DIR);
    create_ctrl("BUTTON", crate::ui::i18n::tf("job.btn.remote"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 580, 74, 52, 26, ID_BTN_SRC_REMOTE);

    create_ctrl("STATIC", t("job.dest"), 0, 240, 114, 85, 20, 0);
    state.dest_edit = create_ctrl("EDIT", initial_dest, WS_BORDER.0 | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0, 330, 110, 190, 26, ID_JOB_DEST);
    crate::ui::accessibility::label_control(state.dest_edit, t("job.dest"), "");
    create_ctrl("BUTTON", t("job.browse_folder"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 524, 110, 52, 26, ID_BTN_DEST_DIR);
    create_ctrl("BUTTON", crate::ui::i18n::tf("job.btn.remote"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 580, 110, 52, 26, ID_BTN_DEST_REMOTE);

    create_ctrl("STATIC", t("job.mode"), 0, 240, 150, 85, 20, 0);
    state.mode_combo = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | crate::ui::dark_controls::combo_owner_draw_bits(),
        330,
        146,
        300,
        240,
        ID_JOB_MODE,
    );
    crate::ui::dark_controls::disable_theming(state.mode_combo);
    crate::ui::dark_controls::set_combo_item_height(state.mode_combo, px(22));
    crate::ui::dark_controls::subclass_dark_combo(state.mode_combo, state.is_dark);
    crate::ui::accessibility::label_control(state.mode_combo, t("job.mode"), "");

    let mut selected_mode_idx = 1;
    for (idx, m) in crate::core::types::TransferMode::ALL.iter().enumerate() {
        let display_name = crate::ui::main_window::MainWindow::transfer_mode_display_name(*m);
        let label_wide = to_wide(display_name);
        let _ = SendMessageW(state.mode_combo, CB_ADDSTRING, WPARAM(0), LPARAM(label_wide.as_ptr() as isize));
        if m.label() == initial_mode || display_name == initial_mode {
            selected_mode_idx = idx;
        }
    }
    let _ = SendMessageW(state.mode_combo, CB_SETCURSEL, WPARAM(selected_mode_idx), LPARAM(0));

    create_ctrl("STATIC", t("job.time"), 0, 240, 186, 85, 20, 0);
    // Fluent Dark/Light Clock Time Picker Button (opens Visual Analog + Digital Clock UI)
    state.time_edit = create_ctrl(
        "BUTTON",
        "02:00",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        330,
        180,
        104,
        28,
        ID_JOB_TIME,
    );
    create_ctrl("BUTTON", "−", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 440, 180, 28, 28, ID_BTN_TIME_DOWN);
    create_ctrl("BUTTON", "+", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 472, 180, 28, 28, ID_BTN_TIME_UP);
    state.time_hint_label = create_ctrl("STATIC", t("job.time_hint"), 0, 330, 212, 300, 18, 0);
    crate::ui::accessibility::label_control(state.time_edit, t("job.time"), t("job.time_hint"));

    state.allow_sync_delete_chk = create_ctrl(
        "BUTTON",
        t("job.allow_sync_delete"),
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
        240,
        234,
        390,
        24,
        ID_JOB_ALLOW_SYNC_DELETE,
    );
    if state.is_dark && !state.allow_sync_delete_chk.is_invalid() {
        crate::ui::dark_controls::disable_theming(state.allow_sync_delete_chk);
    }
    crate::ui::accessibility::label_control(
        state.allow_sync_delete_chk,
        t("job.allow_sync_delete"),
        "",
    );

    // Action buttons (2x2 grid, width 185 DIP each — eliminating clipping)
    create_ctrl("BUTTON", t("job.save"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 240, 264, 185, 32, ID_BTN_SAVE);
    create_ctrl("BUTTON", t("job.load"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 445, 264, 185, 32, ID_BTN_LOAD);
    create_ctrl("BUTTON", t("job.delete"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 240, 304, 185, 32, ID_BTN_DELETE);
    create_ctrl("BUTTON", t("job.schedule"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 445, 304, 185, 32, ID_BTN_SCHED);

    // Status label
    state.status_label = create_ctrl("STATIC", "", 0, 240, 344, 390, 48, 0);
    crate::ui::accessibility::label_control(state.status_label, t("job.title"), "");

    // Close button
    create_ctrl("BUTTON", t("job.close"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 520, 396, 110, 34, ID_BTN_CLOSE);

    // Scheduled tasks section: queried asynchronously on a worker thread via Task Scheduler 2.0 COM.
    state.sched_title = create_ctrl("STATIC", t("job.sched.section"), 0, 20, 442, 420, 20, 0);
    let _ = SendMessageW(
        state.sched_title,
        WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.sched_list = create_ctrl(
        "LISTBOX",
        "",
        WS_VSCROLL.0
            | (LBS_NOTIFY as u32)
            | (LBS_OWNERDRAWFIXED as u32)
            | (LBS_HASSTRINGS as u32)
            | (LBS_NOINTEGRALHEIGHT as u32)
            | WS_TABSTOP.0,
        22,
        470,
        296,
        114,
        ID_SCHED_LIST,
    );
    let _ = SendMessageW(state.sched_list, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(px(30) as isize));
    crate::ui::accessibility::label_control(state.sched_list, t("job.sched.section"), "");
    state.sched_add = create_ctrl(
        "BUTTON",
        t("job.sched.add"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        330,
        464,
        150,
        32,
        ID_BTN_SCHED_ADD,
    );
    state.sched_remove = create_ctrl(
        "BUTTON",
        t("job.sched.remove"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        490,
        464,
        130,
        32,
        ID_BTN_SCHED_REMOVE,
    );
    state.sched_hint = create_ctrl("STATIC", "", 0, 330, 502, 310, 90, ID_SCHED_HINT);
    crate::ui::accessibility::label_control(state.sched_hint, t("job.sched.section"), "");
    populate_scheduled_list(state);
    update_schedule_hint(state);

    // Populate list box
    refresh_list(state);
}

unsafe fn refresh_list(state: &mut JobDialogState) {
    let _ = SendMessageW(state.list_box, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    for j in &state.jobs {
        let wide = to_wide(&j.name);
        let _ = SendMessageW(state.list_box, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
    }
}

/// Fills the scheduled-task listbox from `state.scheduled_tasks`.
unsafe fn populate_scheduled_list(state: &mut JobDialogState) {
    if state.sched_list.is_invalid() {
        return;
    }
    let _ = SendMessageW(state.sched_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    for task in &state.scheduled_tasks {
        let wide = to_wide(task);
        let _ = SendMessageW(
            state.sched_list,
            LB_ADDSTRING,
            WPARAM(0),
            LPARAM(wide.as_ptr() as isize),
        );
    }
}

unsafe fn set_scheduler_controls_enabled(state: &JobDialogState, enabled: bool) {
    for control in [state.sched_add, state.sched_remove] {
        if !control.is_invalid() {
            let _ = EnableWindow(control, enabled);
        }
    }
}

unsafe fn start_scheduler_work<F>(
    state: &mut JobDialogState,
    pending_status: Option<&str>,
    work: F,
) where
    F: FnOnce() -> SchedulerAsyncResult + Send + 'static,
{
    state.sched_busy = true;
    set_scheduler_controls_enabled(state, false);
    if let Some(msg) = pending_status {
        set_text(state.status_label, msg);
    }
    update_schedule_hint(state);

    let alive = Arc::clone(&state.sched_alive);
    let pending = Arc::clone(&state.sched_pending);
    let hwnd_raw = state.hwnd.0 as usize;
    std::thread::spawn(move || {
        let result = work();
        if !alive.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = pending.lock() {
            *guard = Some(result);
        }
        if alive.load(Ordering::Acquire) && hwnd_raw != 0 {
            let _ = PostMessageW(
                HWND(hwnd_raw as *mut core::ffi::c_void),
                MSG_SCHED_DONE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });
}

/// Applies completed async COM Task Scheduler results back on the UI thread.
unsafe fn apply_scheduler_async_result(state: &mut JobDialogState) {
    state.sched_busy = false;
    set_scheduler_controls_enabled(state, true);
    let pending = state
        .sched_pending
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let Some(result) = pending else {
        update_schedule_hint(state);
        return;
    };
    if let Some(status_msg) = result.status_message {
        set_text(state.status_label, &status_msg);
    }
    match result.tasks {
        Ok(tasks) => {
            state.scheduler_error = None;
            state.scheduled_tasks = tasks;
            populate_scheduled_list(state);
            update_schedule_hint(state);
        }
        Err(error) => {
            state.scheduler_error = Some(error.clone());
            state.scheduled_tasks.clear();
            populate_scheduled_list(state);
            set_text(
                state.status_label,
                &fill_template(t("job.sched.unavailable"), &[&error]),
            );
            update_schedule_hint(state);
        }
    }
}

/// Shows the selected job's saved schedule and whether a Windows task exists for it.
unsafe fn update_schedule_hint(state: &mut JobDialogState) {
    if state.sched_hint.is_invalid() {
        return;
    }
    if state.sched_busy {
        set_text(state.sched_hint, t("job.sched.loading"));
        return;
    }
    if let Some(err) = state.scheduler_error.as_deref() {
        set_text(state.sched_hint, err);
        return;
    }
    let selected = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
    let mut lines = Vec::new();
    if let Some(job) = state.jobs.get(selected) {
        if job.schedule.trim().is_empty() {
            lines.push(fill_template(t("job.sched.job_no_schedule"), &[&job.name]));
        } else {
            lines.push(fill_template(
                t("job.sched.job_schedule"),
                &[&job.name, &job.schedule],
            ));
        }
        let task = scheduled_task_name(&job.name);
        if state
            .scheduled_tasks
            .iter()
            .any(|registered| registered == &task)
        {
            lines.push(fill_template(t("job.sched.registered"), &[&task]));
        } else {
            lines.push(t("job.sched.not_registered").to_string());
        }
    } else {
        lines.push(t("job.sched.select_job").to_string());
    }
    if state.scheduled_tasks.is_empty() {
        lines.push(t("job.sched.empty").to_string());
    }
    set_text(state.sched_hint, &lines.join("\n"));
}

/// Applies the job at `index` to the form fields and refreshes the schedule hint.
unsafe fn select_job(state: &mut JobDialogState, index: usize) {
    let Some(job) = state.jobs.get(index).cloned() else {
        return;
    };
    state.selected_idx = index as i32;
    set_text(state.name_edit, &job.name);
    set_text(state.source_edit, &job.source);
    set_text(state.dest_edit, &job.destination);
    for (idx, mode) in crate::core::types::TransferMode::ALL.iter().enumerate() {
        let display_name = crate::ui::main_window::MainWindow::transfer_mode_display_name(*mode);
        if mode.label() == job.mode || display_name == job.mode {
            let _ = SendMessageW(state.mode_combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
            break;
        }
    }
    if !job.schedule.trim().is_empty() {
        set_time_value(state.time_edit, &job.schedule);
    }
    if !state.allow_sync_delete_chk.is_invalid() {
        let _ = SendMessageW(
            state.allow_sync_delete_chk,
            BM_SETCHECK,
            WPARAM(if job.allow_sync_delete { 1 } else { 0 }),
            LPARAM(0),
        );
    }
    set_text(state.status_label, &format!("Selected job '{}'", job.name));
    update_schedule_hint(state);
}

/// Registers the selected job for the time currently shown in the picker (worker thread).
unsafe fn schedule_selected_job(state: &mut JobDialogState) {
    if state.sched_busy {
        return;
    }
    if !crate::platform::license::is_pro_active() {
        set_text(state.status_label, t("job.pro_required"));
        return;
    }
    let selected = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
    let Some(job) = state.jobs.get(selected).cloned() else {
        set_text(state.status_label, t("job.sched.select_job"));
        return;
    };
    let time = get_time_value(state.time_edit);
    let ok_tmpl = t("job.sched.add_ok").to_owned();
    let fail_tmpl = t("job.sched.add_failed").to_owned();
    let loading = t("job.sched.loading").to_owned();
    start_scheduler_work(state, Some(&loading), move || {
        let status_message = match register_task_scheduler(&job, &time) {
            Ok(_) => {
                let task = scheduled_task_name(&job.name);
                let shown_time = normalize_start_time(&time).unwrap_or(time);
                Some(fill_template(&ok_tmpl, &[&task, &shown_time]))
            }
            Err(error) => Some(fill_template(&fail_tmpl, &[&error])),
        };
        SchedulerAsyncResult {
            tasks: list_registered_tasks(),
            status_message,
        }
    });
}

/// Removes the task selected in the scheduled-task listbox (worker thread).
unsafe fn remove_selected_task(state: &mut JobDialogState) {
    if state.sched_busy {
        return;
    }
    let selected = SendMessageW(state.sched_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
    let Some(task) = state.scheduled_tasks.get(selected).cloned() else {
        set_text(state.status_label, t("job.sched.select_task"));
        return;
    };
    let job_name = state
        .jobs
        .iter()
        .find(|job| scheduled_task_name(&job.name) == task)
        .map(|job| job.name.clone());
    match job_name {
        Some(name) => {
            let ok_tmpl = t("job.sched.remove_ok").to_owned();
            let fail_tmpl = t("job.sched.remove_failed").to_owned();
            let loading = t("job.sched.loading").to_owned();
            start_scheduler_work(state, Some(&loading), move || {
                let status_message = match delete_task_scheduler(&name) {
                    Ok(()) => Some(fill_template(&ok_tmpl, &[&task])),
                    Err(error) => Some(fill_template(&fail_tmpl, &[&error])),
                };
                SchedulerAsyncResult {
                    tasks: list_registered_tasks(),
                    status_message,
                }
            });
        }
        None => set_text(
            state.status_label,
            &fill_template(t("job.sched.orphan"), &[&task]),
        ),
    }
}

/// Reads the Fluent Clock Time button as normalized `"HH:MM"`.
unsafe fn get_time_value(control: HWND) -> String {
    let raw = get_text(control);
    let cleaned = raw.trim().trim_start_matches('\u{1F552}').trim();
    normalize_start_time(cleaned).unwrap_or_else(|_| "02:00".to_string())
}

/// Sets the Fluent Clock Time button from an `"HH:MM"` string.
unsafe fn set_time_value(control: HWND, text: &str) {
    if let Ok(norm) = normalize_start_time(text) {
        set_text(control, &norm);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
            control,
            None,
            windows::Win32::Foundation::BOOL(1),
        );
    }
}

unsafe fn step_time_value(control: HWND, delta_minutes: i32) {
    let cur = get_time_value(control);
    let mut parts = cur.split(':');
    let h = parts.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(2);
    let m = parts.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
    let total = (h * 60 + m + delta_minutes).rem_euclid(24 * 60);
    let formatted = format!("{:02}:{:02}", total / 60, total % 60);
    set_time_value(control, &formatted);
}

/// Pops up a Windows 11 Fluent menu of saved Remote Sites (FTP/FTPS/SFTP/WebDAV/NFS) + UNC network share preset.
unsafe fn pick_remote_or_unc_location(
    owner: HWND,
    target_edit: HWND,
    append: bool,
    is_dark: bool,
    dpi: u32,
) {
    use crate::ui::fluent_menu::{FluentMenu, MenuIcon};
    let sites = crate::core::remote::credentials::load_sites();
    let mut menu = FluentMenu::new();
    for (i, site) in sites.iter().enumerate() {
        let label = format!(
            "{} ({} · {}:{})",
            site.name,
            site.protocol.to_ascii_uppercase(),
            site.host,
            site.port
        );
        menu = menu.item((5000 + i) as u32, label).icon(MenuIcon::Globe);
    }
    if !sites.is_empty() {
        menu = menu.separator();
    }
    menu = menu
        .item(5999, crate::ui::i18n::tf("job.unc_label"))
        .icon(MenuIcon::Drive);

    let mut pt = windows::Win32::Foundation::POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mut client_anim: i32 = 1;
    let reduced_motion = SystemParametersInfoW(
        SPI_GETCLIENTAREAANIMATION,
        0,
        Some(&mut client_anim as *mut i32 as *mut std::ffi::c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
        && client_anim == 0;
    if let Some(cmd) = menu.show(owner, pt, is_dark, dpi, reduced_motion) {
        let chosen = if cmd == 5999 {
            Some("\\\\server\\share".to_string())
        } else if cmd >= 5000 && ((cmd - 5000) as usize) < sites.len() {
            let site = &sites[(cmd - 5000) as usize];
            crate::ui::remote_folder_picker::pick_remote_folder_modal(
                owner,
                site,
                None,
                is_dark,
                dpi,
            )
        } else {
            None
        };
        if let Some(url) = chosen {
            if append {
                let current = get_text(target_edit).trim().to_string();
                let combined = if current.is_empty() {
                    url
                } else {
                    format!("{};{}", current, url)
                };
                set_text(target_edit, &combined);
            } else {
                set_text(target_edit, &url);
            }
        }
    }
}

unsafe fn get_text(control: HWND) -> String {
    let len = GetWindowTextLengthW(control);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let actual = GetWindowTextW(control, &mut buf);
    buf.truncate(actual as usize);
    String::from_utf16_lossy(&buf)
}

unsafe fn set_text(control: HWND, text: &str) {
    let wide = to_wide(text);
    let _ = SetWindowTextW(control, PCWSTR::from_raw(wide.as_ptr()));
}

unsafe fn handle_job_dlg_msg(
    state_ptr: *mut JobDialogState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                windows::Win32::Graphics::Gdi::FillRect(dc, &client, state.canvas_brush);

                // Paint 3 Windows 11 Fluent rounded surface cards (Jobs, Config, Task Scheduler)
                let px = |d: i32| (d * state.dpi as i32) / 96;
                let border_col = if state.is_dark {
                    COLORREF(0x003D_3D3D)
                } else {
                    COLORREF(0x00DC_DCDC)
                };
                let pen = windows::Win32::Graphics::Gdi::CreatePen(
                    windows::Win32::Graphics::Gdi::PS_SOLID,
                    px(1).max(1),
                    border_col,
                );
                let old_br = windows::Win32::Graphics::Gdi::SelectObject(
                    dc,
                    HGDIOBJ(state.surface_brush.0),
                );
                let old_pen =
                    windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(pen.0));
                let cards = [
                    (12, 8, 224, 434),
                    (230, 8, 646, 434),
                    (12, 440, 646, 594),
                ];
                for (l, t_y, r, b) in cards {
                    let _ = windows::Win32::Graphics::Gdi::RoundRect(
                        dc,
                        px(l),
                        px(t_y),
                        px(r),
                        px(b),
                        px(8),
                        px(8),
                    );
                }
                windows::Win32::Graphics::Gdi::SelectObject(dc, old_br);
                windows::Win32::Graphics::Gdi::SelectObject(dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        crate::ui::dark_controls::WM_MEASURE_ITEM => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let measure = &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                if measure.CtlID == ID_JOB_LIST as u32 {
                    measure.itemHeight = ((40 * state.dpi as i32) / 96) as u32;
                    return LRESULT(1);
                }
                if measure.CtlID == ID_SCHED_LIST as u32 {
                    measure.itemHeight = ((30 * state.dpi as i32) / 96) as u32;
                    return LRESULT(1);
                }
                if measure.CtlType.0 == crate::ui::dark_controls::ODT_COMBOBOX_TYPE {
                    measure.itemHeight = ((22 * state.dpi as i32) / 96) as u32;
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                let combo_colors = crate::ui::dark_controls::DarkControlColors {
                    sunken_brush: state.sunken_brush,
                    selection_brush: state.accent_brush,
                    text: state.text_primary,
                    text_disabled: state.text_secondary,
                    selection_text: to_color_ref(if state.is_dark {
                        theme::dark::K_TEXT_ON_ACCENT
                    } else {
                        theme::K_TEXT_ON_ACCENT
                    }),
                };
                if crate::ui::dark_controls::draw_combo_item(dis, &combo_colors, state.font) {
                    return LRESULT(1);
                }
                // Fluent Owner-Drawn ListBox cards for Jobs & Scheduled Tasks
                if dis.CtlID as i32 == ID_JOB_LIST || dis.CtlID as i32 == ID_SCHED_LIST {
                    if dis.itemID != u32::MAX {
                        let dc = dis.hDC;
                        let selected = (dis.itemState.0 & 0x0001) != 0;
                        let px = |d: i32| (d * state.dpi as i32) / 96;
                        windows::Win32::Graphics::Gdi::FillRect(dc, &dis.rcItem, state.surface_brush);
                        let card = RECT {
                            left: dis.rcItem.left + px(2),
                            top: dis.rcItem.top + px(2),
                            right: dis.rcItem.right - px(2),
                            bottom: dis.rcItem.bottom - px(2),
                        };
                        let bg = if selected {
                            if state.is_dark { COLORREF(0x0038_3838) } else { COLORREF(0x00E6_F0FA) }
                        } else if state.is_dark {
                            COLORREF(0x0024_2424)
                        } else {
                            COLORREF(0x00F9_F9F9)
                        };
                        let br = CreateSolidBrush(bg);
                        let pen = windows::Win32::Graphics::Gdi::CreatePen(
                            windows::Win32::Graphics::Gdi::PS_SOLID,
                            px(1).max(1),
                            if selected { state.accent_color } else if state.is_dark { COLORREF(0x0036_3636) } else { COLORREF(0x00E2_E2E2) },
                        );
                        let ob = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(br.0));
                        let op = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(pen.0));
                        let _ = windows::Win32::Graphics::Gdi::RoundRect(dc, card.left, card.top, card.right, card.bottom, px(6), px(6));
                        windows::Win32::Graphics::Gdi::SelectObject(dc, ob);
                        windows::Win32::Graphics::Gdi::SelectObject(dc, op);
                        let _ = DeleteObject(HGDIOBJ(br.0));
                        let _ = DeleteObject(HGDIOBJ(pen.0));

                        if selected {
                            let pill = RECT {
                                left: card.left + px(3),
                                top: card.top + px(7),
                                right: card.left + px(6),
                                bottom: card.bottom - px(7),
                            };
                            windows::Win32::Graphics::Gdi::FillRect(dc, &pill, state.accent_brush);
                        }

                        SetBkMode(dc, TRANSPARENT);
                        let idx = dis.itemID as usize;
                        if dis.CtlID as i32 == ID_JOB_LIST {
                            if let Some(job) = state.jobs.get(idx) {
                                let mid = (card.top + card.bottom) / 2;
                                let of = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(state.bold_font.0));
                                SetTextColor(dc, state.text_primary);
                                let mut nw = to_wide(&job.name);
                                let mut nr = RECT { left: card.left + px(12), top: card.top + px(3), right: card.right - px(8), bottom: mid + px(1) };
                                windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut nw, &mut nr, windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8824));
                                let _ = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(state.font.0));
                                SetTextColor(dc, state.text_secondary);
                                let sub = format!("{} · {}", if job.schedule.is_empty() { "02:00" } else { &job.schedule }, job.mode);
                                let mut sw = to_wide(&sub);
                                let mut sr = RECT { left: card.left + px(12), top: mid, right: card.right - px(8), bottom: card.bottom - px(2) };
                                windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut sw, &mut sr, windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8824));
                                windows::Win32::Graphics::Gdi::SelectObject(dc, of);
                            }
                        } else if let Some(task) = state.scheduled_tasks.get(idx) {
                            let of = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(state.font.0));
                            SetTextColor(dc, state.text_primary);
                            let mut tw = to_wide(task);
                            let mut tr = RECT { left: card.left + px(12), top: card.top, right: card.right - px(8), bottom: card.bottom };
                            windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut tw, &mut tr, windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(0x0000_8824));
                            windows::Win32::Graphics::Gdi::SelectObject(dc, of);
                        }
                    }
                    return LRESULT(1);
                }
                if dis.CtlID as i32 == ID_JOB_TIME {
                    let time_str = get_time_value(state.time_edit);
                    let label = format!("🕒 {}", time_str);
                    let is_pressed = (dis.itemState.0 & 0x0001) != 0;
                    let is_disabled = (dis.itemState.0 & 0x0004) != 0;
                    draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        &label,
                        false,
                        is_pressed,
                        is_disabled,
                        state.is_dark,
                        state.bold_font,
                    );
                    return LRESULT(1);
                }
                let (txt, accent) = match dis.CtlID as i32 {
                    ID_BTN_LOAD => (t("job.load"), true),
                    ID_BTN_SAVE => (t("job.save"), false),
                    ID_BTN_DELETE => (t("job.delete"), false),
                    ID_BTN_SCHED => (t("job.schedule"), false),
                    ID_BTN_SCHED_ADD => (t("job.sched.add"), false),
                    ID_BTN_SCHED_REMOVE => (t("job.sched.remove"), false),
                    ID_BTN_CLOSE => (t("job.close"), false),
                    ID_BTN_SRC_FILE => (t("job.browse_file"), false),
                    ID_BTN_SRC_DIR => (t("job.browse_folder"), false),
                    ID_BTN_SRC_REMOTE => (crate::ui::i18n::tf("job.btn.remote"), false),
                    ID_BTN_DEST_DIR => (t("job.browse_folder"), false),
                    ID_BTN_DEST_REMOTE => (crate::ui::i18n::tf("job.btn.remote"), false),
                    ID_BTN_TIME_DOWN => ("−", false),
                    ID_BTN_TIME_UP => ("+", false),
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                };
                let is_pressed = (dis.itemState.0 & 0x0001) != 0;
                let is_disabled = (dis.itemState.0 & 0x0004) != 0;
                let font = if accent { state.bold_font } else { state.font };
                draw_fluent_button(
                    dis.hDC,
                    &dis.rcItem,
                    txt,
                    accent,
                    is_pressed,
                    is_disabled,
                    state.is_dark,
                    font,
                );
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let child = HWND(lparam.0 as *mut core::ffi::c_void);
                SetBkMode(dc, TRANSPARENT);
                SetBkColor(dc, state.canvas_color);
                if child == state.status_label {
                    SetTextColor(dc, state.accent_color);
                } else if child == state.time_hint_label || child == state.sched_hint {
                    SetTextColor(dc, state.text_secondary);
                } else {
                    SetTextColor(dc, state.text_primary);
                }
                return LRESULT(state.surface_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetBkColor(dc, state.sunken_color);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.sunken_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let child = HWND(lparam.0 as *mut core::ffi::c_void);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, state.text_primary);
                if child == state.allow_sync_delete_chk {
                    return LRESULT(state.surface_brush.0 as isize);
                }
                SetBkColor(dc, state.canvas_color);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let _ = hwnd;
            if state_ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let state = &mut *state_ptr;
            let id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;

            match id {
                ID_JOB_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    select_job(state, sel);
                }
                ID_SCHED_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.sched_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(task) = state.scheduled_tasks.get(sel).cloned() {
                        if let Some(index) = state
                            .jobs
                            .iter()
                            .position(|job| scheduled_task_name(&job.name) == task)
                        {
                            let _ = SendMessageW(
                                state.list_box,
                                LB_SETCURSEL,
                                WPARAM(index),
                                LPARAM(0),
                            );
                            select_job(state, index);
                        } else {
                            set_text(
                                state.sched_hint,
                                &fill_template(t("job.sched.orphan"), &[&task]),
                            );
                        }
                    }
                }
                ID_BTN_SRC_FILE => {
                    let files = crate::ui::dialogs::browse_for_files(hwnd);
                    if !files.is_empty() {
                        let current = get_text(state.source_edit).trim().to_string();
                        let new_paths = files.join(";");
                        let combined = if current.is_empty() {
                            new_paths
                        } else {
                            format!("{};{}", current, new_paths)
                        };
                        set_text(state.source_edit, &combined);
                    }
                }
                ID_BTN_SRC_DIR => {
                    let folders = crate::ui::dialogs::browse_for_folders(hwnd);
                    if !folders.is_empty() {
                        let current = get_text(state.source_edit).trim().to_string();
                        let new_paths = folders.join(";");
                        let combined = if current.is_empty() {
                            new_paths
                        } else {
                            format!("{};{}", current, new_paths)
                        };
                        set_text(state.source_edit, &combined);
                    }
                }
                ID_BTN_SRC_REMOTE => {
                    pick_remote_or_unc_location(
                        hwnd,
                        state.source_edit,
                        true,
                        state.is_dark,
                        state.dpi,
                    );
                }
                ID_BTN_DEST_DIR => {
                    if let Some(folder) = crate::ui::dialogs::browse_for_folder(hwnd) {
                        set_text(state.dest_edit, &folder);
                    }
                }
                ID_BTN_DEST_REMOTE => {
                    pick_remote_or_unc_location(
                        hwnd,
                        state.dest_edit,
                        false,
                        state.is_dark,
                        state.dpi,
                    );
                }
                ID_BTN_SAVE => {
                    let name = get_text(state.name_edit).trim().to_string();
                    let source = get_text(state.source_edit).trim().to_string();
                    let dest = get_text(state.dest_edit).trim().to_string();
                    let time = get_time_value(state.time_edit);

                    if name.is_empty() || source.is_empty() || dest.is_empty() {
                        set_text(state.status_label, t("job.err.required_fields"));
                        return LRESULT(0);
                    }

                    let mode_idx = SendMessageW(state.mode_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    let selected_mode = if (0..crate::core::types::TransferMode::ALL.len() as isize).contains(&mode_idx) {
                        crate::core::types::TransferMode::ALL[mode_idx as usize]
                    } else {
                        crate::core::types::TransferMode::DiffSizeDate
                    };

                    let existing = state.jobs.iter().find(|j| j.name == name).cloned();
                    let new_job = JobDefinition {
                        name: name.clone(),
                        source,
                        destination: dest,
                        mode: selected_mode.label().to_string(),
                        include_filter: existing
                            .as_ref()
                            .map(|j| j.include_filter.clone())
                            .unwrap_or_default(),
                        exclude_filter: existing
                            .as_ref()
                            .map(|j| j.exclude_filter.clone())
                            .unwrap_or_default(),
                        verify: existing
                            .as_ref()
                            .map(|j| j.verify)
                            .unwrap_or(false)
                            || selected_mode == crate::core::types::TransferMode::VerifyOnly,
                        preserve_acl: existing.as_ref().map(|j| j.preserve_acl).unwrap_or(false),
                        preserve_timestamps: existing
                            .as_ref()
                            .map(|j| j.preserve_timestamps)
                            .unwrap_or(true),
                        schedule: time,
                        allow_sync_delete: !state.allow_sync_delete_chk.is_invalid()
                            && SendMessageW(
                                state.allow_sync_delete_chk,
                                BM_GETCHECK,
                                WPARAM(0),
                                LPARAM(0),
                            )
                            .0 == 1,
                    };

                    if let Some(pos) = state.jobs.iter().position(|j| j.name == name) {
                        state.jobs[pos] = new_job;
                    } else {
                        state.jobs.push(new_job);
                    }

                    let _ = save_jobs(&state.jobs);
                    refresh_list(state);
                    update_schedule_hint(state);
                    set_text(
                        state.status_label,
                        &crate::ui::i18n::fill_template(t("job.status.saved"), &[&name]),
                    );
                }
                ID_BTN_LOAD => {
                    let sel = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(job) = state.jobs.get(sel) {
                        state.loaded_job = Some(job.clone());
                        let _ = DestroyWindow(hwnd);
                    } else {
                        set_text(state.status_label, t("job.status.select_to_load"));
                    }
                }
                ID_BTN_DELETE => {
                    let sel = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if sel < state.jobs.len() {
                        let removed = state.jobs.remove(sel);
                        let _ = save_jobs(&state.jobs);
                        refresh_list(state);
                        let status_msg = crate::ui::i18n::fill_template(
                            t("job.status.deleted"),
                            &[&removed.name],
                        );
                        let removed_name = removed.name;
                        set_text(state.status_label, &status_msg);
                        start_scheduler_work(state, None, move || {
                            let _ = delete_task_scheduler(&removed_name);
                            SchedulerAsyncResult {
                                tasks: list_registered_tasks(),
                                status_message: Some(status_msg),
                            }
                        });
                    }
                }
                ID_BTN_SCHED | ID_BTN_SCHED_ADD => {
                    schedule_selected_job(state);
                }
                ID_BTN_SCHED_REMOVE => {
                    remove_selected_task(state);
                }
                ID_JOB_TIME => {
                    let mut anchor = RECT::default();
                    let _ = GetWindowRect(state.time_edit, &mut anchor);
                    let cur = get_time_value(state.time_edit);
                    if let Some(picked) = crate::ui::fluent_pickers::show_fluent_clock_popup(
                        hwnd,
                        anchor,
                        &cur,
                        state.dpi,
                        state.is_dark,
                    ) {
                        set_time_value(state.time_edit, &picked);
                    }
                }
                ID_BTN_TIME_DOWN => {
                    step_time_value(state.time_edit, -30);
                }
                ID_BTN_TIME_UP => {
                    step_time_value(state.time_edit, 30);
                }
                ID_BTN_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        MSG_SCHED_DONE => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                apply_scheduler_async_result(state);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                state.sched_alive.store(false, Ordering::Release);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
