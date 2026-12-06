//! Fluent dark/light Per-Monitor DPI-aware progress window for Self-Hosting SFX (`SCPYSFX!`).
//!
//! When `SuperCopy.exe` detects a valid `SCPYSFX!` footer appended to itself on launch, this
//! compact native window extracts the embedded payload to a sibling folder (or `--dest <dir>`),
//! shows an animated Fluent progress bar, and opens the extracted folder in Windows Explorer.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetWindowLongPtrW, KillTimer, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, BS_OWNERDRAW, CREATESTRUCTW, CW_USEDEFAULT,
    GWLP_USERDATA, IDC_ARROW, IDI_APPLICATION, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW,
    SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_NCCREATE, WM_PAINT,
    WM_SETFONT, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

use crate::core::path_utils::to_wide;
use crate::core::sfx::{
    default_sfx_extract_dir, extract_sfx_executable, SfxExtractSummary, SfxFooter,
};
use crate::ui::theme::{self, ColorToken};

const SFX_CLASS_NAME: &str = "SuperCopyFluentSfxWindow";
const ID_CANCEL_BTN: usize = 2001;
const WM_SFX_DONE: u32 = WM_APP + 210;
const TIMER_ANIM_ID: usize = 1;

const BASE_DIP_W: i32 = 460;
const BASE_DIP_H: i32 = 178;

#[derive(Default)]
struct SharedExtractState {
    current_item: String,
    files_done: u64,
    total_files: u64,
    bytes_done: u64,
    total_bytes: u64,
    result: Option<Result<SfxExtractSummary, String>>,
}

struct WindowState {
    is_dark: bool,
    dpi: u32,
    title: String,
    dest_display: String,
    shared: Arc<Mutex<SharedExtractState>>,
    cancel: Arc<AtomicBool>,
    display_progress: f32,
    font_title: HFONT,
    font_body: HFONT,
    cancel_btn: HWND,
    finished: bool,
}

impl WindowState {
    fn rebuild_fonts(&mut self) {
        unsafe {
            if !self.font_title.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_title.0));
            }
            if !self.font_body.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_body.0));
            }
            let face = to_wide("Segoe UI");
            let title_px = -((16.0 * self.dpi as f32 / 96.0).round() as i32);
            let body_px = -((13.0 * self.dpi as f32 / 96.0).round() as i32);
            self.font_title = CreateFontW(
                title_px,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR::from_raw(face.as_ptr()),
            );
            self.font_body = CreateFontW(
                body_px,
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
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR::from_raw(face.as_ptr()),
            );
            if !self.cancel_btn.0.is_null() {
                SendMessageW(
                    self.cancel_btn,
                    WM_SETFONT,
                    WPARAM(self.font_body.0 as usize),
                    LPARAM(1),
                );
            }
        }
    }

    fn layout_controls(&self, hwnd: HWND) {
        if self.cancel_btn.0.is_null() {
            return;
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let scale = |dip: i32| ((dip as f32) * (self.dpi as f32) / 96.0).round() as i32;
        let btn_w = scale(96);
        let btn_h = scale(30);
        let margin = scale(20);
        let x = (rc.right - margin - btn_w).max(margin);
        let y = (rc.bottom - scale(16) - btn_h).max(scale(110));
        unsafe {
            let _ = SetWindowPos(
                self.cancel_btn,
                HWND::default(),
                x,
                y,
                btn_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        unsafe {
            if !self.font_title.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_title.0));
            }
            if !self.font_body.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_body.0));
            }
        }
    }
}

/// Runs Self-Hosting SFX extraction for `exe_path` into `dest_override` (or `<exe_dir>/<exe_stem>`).
///
/// - When `silent` is `true`, extracts headlessly without showing a window.
/// - Otherwise shows a compact Fluent dark/light progress window, auto-opens the extracted folder
///   in Windows Explorer on success (unless `open_explorer == false`), and returns process exit code.
pub fn run_sfx_self_extract(
    exe_path: &Path,
    footer: &SfxFooter,
    dest_override: Option<&Path>,
    silent: bool,
    open_explorer: bool,
) -> u8 {
    let dest_dir: PathBuf = dest_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_sfx_extract_dir(exe_path));

    if silent {
        return match extract_sfx_executable(exe_path, &dest_dir, None, &mut |_| {}) {
            Ok(_) => {
                if open_explorer {
                    open_folder_in_explorer(&dest_dir);
                }
                0
            }
            Err(_) => 1,
        };
    }

    let is_dark = detect_system_dark_mode();
    let shared = Arc::new(Mutex::new(SharedExtractState {
        total_files: footer.file_count as u64,
        total_bytes: footer.total_uncompressed_bytes,
        ..SharedExtractState::default()
    }));
    let cancel = Arc::new(AtomicBool::new(false));

    let title = format!(
        "SuperCopy — Extracting {}",
        exe_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Archive")
    );
    let mut state = Box::new(WindowState {
        is_dark,
        dpi: 96,
        title: title.clone(),
        dest_display: dest_dir.to_string_lossy().into_owned(),
        shared: Arc::clone(&shared),
        cancel: Arc::clone(&cancel),
        display_progress: 0.0,
        font_title: HFONT::default(),
        font_body: HFONT::default(),
        cancel_btn: HWND::default(),
        finished: false,
    });

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let class_wide = to_wide(SFX_CLASS_NAME);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(sfx_wnd_proc),
        hInstance: hinstance.into(),
        hIcon: unsafe { LoadIconW(hinstance, PCWSTR(1 as *const u16)).unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default()) },
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let init_dpi = 96u32;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: BASE_DIP_W,
        bottom: BASE_DIP_H,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, Default::default(), init_dpi);
    }
    let title_wide = to_wide(&title);
    let state_ptr = &mut *state as *mut WindowState as *const core::ffi::c_void;
    let hwnd = match unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR::from_raw(class_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            hinstance,
            Some(state_ptr),
        )
    } {
        Ok(h) => h,
        Err(_) => {
            return match extract_sfx_executable(exe_path, &dest_dir, None, &mut |_| {}) {
                Ok(_) => 0,
                Err(_) => 1,
            };
        }
    };

    // Scale window accurately to the monitor DPI it landed on.
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    if actual_dpi != init_dpi {
        state.dpi = actual_dpi;
        let mut dpi_rect = RECT {
            left: 0,
            top: 0,
            right: ((BASE_DIP_W as f32) * (actual_dpi as f32) / 96.0).round() as i32,
            bottom: ((BASE_DIP_H as f32) * (actual_dpi as f32) / 96.0).round() as i32,
        };
        unsafe {
            let _ =
                AdjustWindowRectExForDpi(&mut dpi_rect, style, false, Default::default(), actual_dpi);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                dpi_rect.right - dpi_rect.left,
                dpi_rect.bottom - dpi_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
            );
        }
        state.rebuild_fonts();
        state.layout_controls(hwnd);
    }

    crate::ui::main_window::update_window_dark_mode(hwnd, is_dark);
    center_window_on_work_area(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetTimer(hwnd, TIMER_ANIM_ID, 33, None);
    }

    // Spawn extraction on background worker thread; never touch UI from worker.
    let worker_exe = exe_path.to_path_buf();
    let worker_dest = dest_dir.clone();
    let worker_shared = Arc::clone(&shared);
    let worker_cancel = Arc::clone(&cancel);
    let hwnd_raw = hwnd.0 as isize;
    let worker = std::thread::spawn(move || {
        let res = extract_sfx_executable(
            &worker_exe,
            &worker_dest,
            Some(&worker_cancel),
            &mut |prog| {
                if let Ok(mut guard) = worker_shared.lock() {
                    guard.current_item = prog.current_item;
                    guard.files_done = prog.files_done;
                    guard.total_files = prog.total_files;
                    guard.bytes_done = prog.bytes_done;
                    guard.total_bytes = prog.total_bytes;
                }
            },
        );
        if let Ok(mut guard) = worker_shared.lock() {
            guard.result = Some(res);
        }
        unsafe {
            let _ = PostMessageW(
                HWND(hwnd_raw as *mut core::ffi::c_void),
                WM_SFX_DONE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });

    // Standard Win32 message loop.
    let mut msg = MSG::default();
    unsafe {
        while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, HWND::default(), 0, 0)
            .as_bool()
        {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = worker.join();

    let final_res = shared
        .lock()
        .ok()
        .and_then(|mut g| g.result.take())
        .unwrap_or_else(|| Err("Extraction aborted".to_string()));

    match final_res {
        Ok(_) => {
            if open_explorer && !cancel.load(Ordering::Relaxed) {
                open_folder_in_explorer(&dest_dir);
            }
            0
        }
        Err(err) => {
            if !cancel.load(Ordering::Relaxed) {
                let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(
                    "SuperCopy Self-Extractor",
                    format!("Extraction failed:\n{err}"),
                )
                .button("OK", true);
                let _ = crate::ui::fluent_dialog::show_fluent_message(
                    HWND::default(),
                    &spec,
                    is_dark,
                    actual_dpi,
                );
            }
            1
        }
    }
}

unsafe extern "system" fn sfx_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        crate::ui::ffi_safety::set_window_long_ptr(
            hwnd,
            GWLP_USERDATA,
            cs.lpCreateParams as isize,
        );
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_CREATE => {
            state.dpi = GetDpiForWindow(hwnd).max(96);
            state.rebuild_fonts();
            let btn_cls = to_wide("BUTTON");
            let btn_txt = to_wide("Cancel");
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            state.cancel_btn = CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(btn_cls.as_ptr()),
                PCWSTR::from_raw(btn_txt.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                80,
                28,
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::HMENU(
                    ID_CANCEL_BTN as *mut core::ffi::c_void,
                ),
                hinstance,
                None,
            )
            .unwrap_or_default();
            SendMessageW(
                state.cancel_btn,
                WM_SETFONT,
                WPARAM(state.font_body.0 as usize),
                LPARAM(1),
            );
            state.layout_controls(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            state.dpi = new_dpi.max(96);
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            state.rebuild_fonts();
            state.layout_controls(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if dis.CtlID == ID_CANCEL_BTN as u32 {
                let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
                let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
                theme::draw_fluent_button(
                    dis.hDC,
                    &dis.rcItem,
                    "Cancel",
                    false,
                    pressed,
                    disabled,
                    state.is_dark,
                    state.font_body,
                );
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if (wparam.0 & 0xFFFF) == ID_CANCEL_BTN {
                state.cancel.store(true, Ordering::SeqCst);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let target_frac = state
                .shared
                .lock()
                .map(|g| {
                    if g.total_bytes > 0 {
                        (g.bytes_done as f32 / g.total_bytes as f32).clamp(0.0, 1.0)
                    } else if g.total_files > 0 {
                        (g.files_done as f32 / g.total_files as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            state.display_progress += (target_frac - state.display_progress) * 0.35;
            if (target_frac - state.display_progress).abs() < 0.002 {
                state.display_progress = target_frac;
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SFX_DONE => {
            state.finished = true;
            state.display_progress = 1.0;
            let _ = InvalidateRect(hwnd, None, false);
            std::thread::sleep(Duration::from_millis(120));
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            state.cancel.store(true, Ordering::SeqCst);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_ANIM_ID);
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_sfx_window(hwnd, state);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_sfx_window(hwnd: HWND, state: &WindowState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);

    let palette = if state.is_dark {
        theme::make_dark_palette()
    } else {
        theme::make_light_palette()
    };
    let to_cr = |tok: ColorToken| -> COLORREF {
        let rgb = palette.colors[tok as usize].rgb;
        COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
    };
    let bg_cr = to_cr(ColorToken::Canvas);
    let text_cr = to_cr(ColorToken::TextPrimary);
    let sub_cr = to_cr(ColorToken::TextSecondary);
    let track_cr = to_cr(ColorToken::ProgressTrack);
    let accent_cr = to_cr(ColorToken::ProgressFill);

    let bg_brush = CreateSolidBrush(bg_cr);
    FillRect(hdc, &rc, bg_brush);
    let _ = DeleteObject(HGDIOBJ(bg_brush.0));

    let scale = |dip: i32| ((dip as f32) * (state.dpi as f32) / 96.0).round() as i32;
    let margin = scale(20);
    let inner_w = (rc.right - margin * 2).max(120);

    let (current_item, files_done, total_files, pct) = state
        .shared
        .lock()
        .map(|g| {
            let p = (state.display_progress * 100.0).round().clamp(0.0, 100.0) as u32;
            (g.current_item.clone(), g.files_done, g.total_files, p)
        })
        .unwrap_or_default();

    SetBkMode(hdc, TRANSPARENT);

    // Title
    let old_font = SelectObject(hdc, HGDIOBJ(state.font_title.0));
    SetTextColor(hdc, text_cr);
    let mut title_rc = RECT {
        left: margin,
        top: scale(16),
        right: margin + inner_w,
        bottom: scale(40),
    };
    let mut title_w = to_wide(&state.title);
    let _ = DrawTextW(
        hdc,
        &mut title_w,
        &mut title_rc,
        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    // Destination subtitle
    SelectObject(hdc, HGDIOBJ(state.font_body.0));
    SetTextColor(hdc, sub_cr);
    let mut dest_rc = RECT {
        left: margin,
        top: scale(44),
        right: margin + inner_w,
        bottom: scale(64),
    };
    let mut dest_w = to_wide(&format!("To: {}", state.dest_display));
    let _ = DrawTextW(
        hdc,
        &mut dest_w,
        &mut dest_rc,
        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    // Fluent rounded progress track + fill
    let bar_top = scale(74);
    let bar_h = scale(10);
    let radius = scale(5);
    let track_brush: HBRUSH = CreateSolidBrush(track_cr);
    let track_pen = CreatePen(PS_SOLID, 1, track_cr);
    let old_brush = SelectObject(hdc, HGDIOBJ(track_brush.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(track_pen.0));
    let _ = RoundRect(
        hdc,
        margin,
        bar_top,
        margin + inner_w,
        bar_top + bar_h,
        radius,
        radius,
    );

    let fill_w = ((inner_w as f32) * state.display_progress.clamp(0.0, 1.0)).round() as i32;
    if fill_w > scale(4) {
        let fill_brush = CreateSolidBrush(accent_cr);
        let fill_pen = CreatePen(PS_SOLID, 1, accent_cr);
        SelectObject(hdc, HGDIOBJ(fill_brush.0));
        SelectObject(hdc, HGDIOBJ(fill_pen.0));
        let _ = RoundRect(
            hdc,
            margin,
            bar_top,
            margin + fill_w,
            bar_top + bar_h,
            radius,
            radius,
        );
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(fill_brush.0));
        let _ = DeleteObject(HGDIOBJ(fill_pen.0));
    } else {
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
    }
    let _ = DeleteObject(HGDIOBJ(track_brush.0));
    let _ = DeleteObject(HGDIOBJ(track_pen.0));

    // Status line
    SetTextColor(hdc, text_cr);
    let status_text = if current_item.is_empty() {
        format!("{pct}%  ({files_done} / {total_files} files)")
    } else {
        format!("{pct}%  ({files_done} / {total_files}) — {current_item}")
    };
    let mut st_rc = RECT {
        left: margin,
        top: scale(94),
        right: margin + inner_w,
        bottom: scale(116),
    };
    let mut st_w = to_wide(&status_text);
    let _ = DrawTextW(
        hdc,
        &mut st_w,
        &mut st_rc,
        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    SelectObject(hdc, old_font);
    let _ = EndPaint(hwnd, &ps);
}

fn center_window_on_work_area(hwnd: HWND) {
    let mut work = RECT::default();
    let mut win = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut win);
        let w = win.right - win.left;
        let h = win.bottom - win.top;
        let x = work.left + ((work.right - work.left - w) / 2).max(0);
        let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            x,
            y,
            0,
            0,
            SWP_NOZORDER | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        );
    }
}

fn open_folder_in_explorer(dir: &Path) {
    let op = to_wide("open");
    let target = to_wide(&dir.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            PCWSTR::from_raw(op.as_ptr()),
            PCWSTR::from_raw(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn detect_system_dark_mode() -> bool {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };
    let subkey = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = to_wide("AppsUseLightTheme");
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let mut data: u32 = 0;
            let mut data_len = std::mem::size_of::<u32>() as u32;
            let ok = RegQueryValueExW(
                hkey,
                PCWSTR::from_raw(value.as_ptr()),
                None,
                None,
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut data_len),
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            if ok {
                return data == 0;
            }
        }
    }
    true
}
