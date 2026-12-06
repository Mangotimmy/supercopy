//! Windows 11 Fluent Environment-Variables-style Pattern List Editor Dialog (`src/ui/list_editor_dialog.rs`).
//!
//! Features:
//! - Full Fluent UI dark/light theming (`DWMWA_USE_IMMERSIVE_DARK_MODE`, `DWMWCP_ROUND`,
//!   custom owner-drawn Fluent buttons via `draw_fluent_button`, dark-themed `DarkMode_Explorer` scrollbar).
//! - Per-monitor DPI scaling (`GetDpiForWindow` / `WM_DPICHANGED`).
//! - Smooth Fluent open fade animation (`AnimateWindow` when reduced motion is off).
//! - Root-owner modal locking (`GetAncestor(GA_ROOT)`), safe `GWLP_USERDATA` cleanup, and `WM_QUIT` propagation.

use std::path::Path;

use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, FillRect, GetDC, GetDeviceCaps,
    GetSysColorBrush, ReleaseDC, RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_SWISS, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, LOGPIXELSX, OUT_DEFAULT_PRECIS, PS_SOLID,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    AnimateWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor,
    GetClientRect, GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IsDialogMessageW, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, AW_BLEND,
    BS_OWNERDRAW, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, ES_LEFT, GA_ROOT, GWLP_USERDATA, HMENU,
    IDC_ARROW, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LB_ADDSTRING, LB_DELETESTRING, LB_GETCOUNT,
    LB_GETCURSEL, LB_GETTEXT, LB_GETTEXTLEN, LB_INSERTSTRING, LB_SETCURSEL, MSG, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORDLG,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM,
    WM_ERASEBKGND, WM_KEYDOWN, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::ui::i18n::t;
use crate::ui::theme::draw_fluent_button;

const ID_LIST: i32 = 2001;
const ID_INPUT: i32 = 2002;
const ID_BTN_NEW: i32 = 2003;
const ID_BTN_EDIT: i32 = 2004;
const ID_BTN_BROWSE: i32 = 2005;
const ID_BTN_DELETE: i32 = 2006;
const ID_BTN_UP: i32 = 2007;
const ID_BTN_DOWN: i32 = 2008;
const ID_BTN_OK: i32 = 2009;
const ID_BTN_CANCEL: i32 = 2010;

const LBN_SELCHANGE: u16 = 1;
const LBN_DBLCLK: u16 = 2;

/// Splits a semicolon-separated filter pattern string into clean non-empty entries.
pub fn split_patterns(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Joins filter pattern entries back into a semicolon-separated string.
pub fn join_patterns(items: &[String]) -> String {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out.join(";")
}

struct EditorState {
    _hwnd: HWND,
    dpi: u32,
    list: HWND,
    input: HWND,
    is_folders: bool,
    dark: bool,
    bg_brush: HBRUSH,
    card_brush: HBRUSH,
    edit_brush: HBRUSH,
    font: HFONT,
    accepted: bool,
    result: String,
    done: bool,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn scale(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi as i64) + 48) as i32 / 96
}

fn query_dpi(hwnd: HWND) -> u32 {
    unsafe {
        if !hwnd.is_invalid() {
            if let Ok(u32_mod) = LoadLibraryW(w!("user32.dll")) {
                if let Some(p) = GetProcAddress(u32_mod, s!("GetDpiForWindow")) {
                    let f: unsafe extern "system" fn(HWND) -> u32 = std::mem::transmute(p);
                    let d = f(hwnd);
                    if d >= 72 {
                        return d;
                    }
                }
            }
        }
        let dc = GetDC(HWND::default());
        if !dc.is_invalid() {
            let d = GetDeviceCaps(dc, LOGPIXELSX);
            ReleaseDC(HWND::default(), dc);
            if d >= 72 {
                return d as u32;
            }
        }
    }
    96
}

fn apply_dark_scrollbar_theme(hwnd: HWND, dark: bool) {
    unsafe {
        if let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) {
            if let Some(p) = GetProcAddress(ux, s!("SetWindowTheme")) {
                let f: unsafe extern "system" fn(HWND, PCWSTR, PCWSTR) -> i32 =
                    std::mem::transmute(p);
                let theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
                let _ = f(hwnd, theme, PCWSTR::null());
            }
        }
    }
}

fn get_edit_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let got = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(buf.len())])
    }
}

fn set_edit_text(hwnd: HWND, s: &str) {
    let w = to_wide(s);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(w.as_ptr()));
    }
}

fn lb_get_text(list: HWND, idx: isize) -> Option<String> {
    if idx < 0 {
        return None;
    }
    unsafe {
        let len = SendMessageW(list, LB_GETTEXTLEN, WPARAM(idx as usize), LPARAM(0)).0;
        if len < 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let got = SendMessageW(
            list,
            LB_GETTEXT,
            WPARAM(idx as usize),
            LPARAM(buf.as_mut_ptr() as isize),
        )
        .0;
        if got < 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..(got as usize).min(buf.len())]))
    }
}

fn lb_add(list: HWND, item: &str) -> isize {
    let w = to_wide(item);
    unsafe { SendMessageW(list, LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize)).0 }
}

fn lb_insert(list: HWND, idx: isize, item: &str) -> isize {
    let w = to_wide(item);
    unsafe { SendMessageW(list, LB_INSERTSTRING, WPARAM(idx as usize), LPARAM(w.as_ptr() as isize)).0 }
}

fn lb_collect(list: HWND) -> Vec<String> {
    let count = unsafe { SendMessageW(list, LB_GETCOUNT, WPARAM(0), LPARAM(0)).0 }.max(0);
    let mut items = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Some(s) = lb_get_text(list, i) {
            items.push(s);
        }
    }
    items
}

/// Opens the Fluent dark/light DPI-aware Environment-Variables-style list editor dialog.
pub fn show_pattern_list_editor(
    owner: HWND,
    title: &str,
    initial_csv: &str,
    is_folders: bool,
    dark: bool,
) -> Option<String> {
    let class_name = to_wide("SuperCopyPatternListEditorFluent");
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(editor_wnd_proc),
        hInstance: hinst,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let dpi = query_dpi(owner);
    let dlg_w = scale(580, dpi);
    let dlg_h = scale(420, dpi);
    let (mut x, mut y) = (200, 160);
    let top_owner = unsafe {
        if !owner.is_invalid() {
            let root = GetAncestor(owner, GA_ROOT);
            if !root.is_invalid() { root } else { owner }
        } else {
            owner
        }
    };
    if !top_owner.is_invalid() {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(top_owner, &mut rc) }.is_ok() {
            x = rc.left + ((rc.right - rc.left) - dlg_w) / 2;
            y = rc.top + ((rc.bottom - rc.top) - dlg_h) / 2;
        }
    }

    let title_w = to_wide(title);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            dlg_w,
            dlg_h,
            Some(&top_owner),
            None,
            hinst,
            None,
        )
    }
    .ok()?;

    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }

    let font_face = to_wide("Segoe UI");
    let font = unsafe {
        CreateFontW(
            -scale(14, dpi),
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
            PCWSTR::from_raw(font_face.as_ptr()),
        )
    };
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(if dark { 0x001C_1C1C } else { 0x00F3_F3F3 })) };
    let card_brush = unsafe { CreateSolidBrush(COLORREF(if dark { 0x0026_2626 } else { 0x00FF_FFFF })) };
    let edit_brush = unsafe { CreateSolidBrush(COLORREF(if dark { 0x002B_2B2B } else { 0x00FF_FFFF })) };

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let pad = scale(16, dpi);
    let btn_w = scale(116, dpi);
    let btn_h = scale(32, dpi);
    let gap = scale(8, dpi);
    let list_w = (cw - pad * 3 - btn_w).max(scale(220, dpi));
    let input_h = scale(30, dpi);
    let footer_h = scale(48, dpi);
    let list_h = (ch - pad * 3 - input_h - footer_h).max(scale(130, dpi));

    let list_cls = to_wide("LISTBOX");
    let edit_cls = to_wide("EDIT");
    let btn_cls = to_wide("BUTTON");
    let empty_w = to_wide("");

    let list = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(list_cls.as_ptr()),
            PCWSTR::from_raw(empty_w.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | WS_VSCROLL.0
                    | WS_TABSTOP.0
                    | LBS_NOTIFY as u32
                    | LBS_NOINTEGRALHEIGHT as u32,
            ),
            pad,
            pad,
            list_w,
            list_h,
            Some(&hwnd),
            Some(&HMENU(ID_LIST as isize as *mut core::ffi::c_void)),
            hinst,
            None,
        )
    }
    .unwrap_or_default();
    apply_dark_scrollbar_theme(list, dark);

    let input = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(edit_cls.as_ptr()),
            PCWSTR::from_raw(empty_w.as_ptr()),
            WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | WS_TABSTOP.0
                    | ES_AUTOHSCROLL as u32
                    | ES_LEFT as u32,
            ),
            pad,
            pad + list_h + gap,
            list_w,
            input_h,
            Some(&hwnd),
            Some(&HMENU(ID_INPUT as isize as *mut core::ffi::c_void)),
            hinst,
            None,
        )
    }
    .unwrap_or_default();

    let bx = pad * 2 + list_w;
    let side_buttons: &[(i32, &str)] = &[
        (ID_BTN_NEW, t("list_editor.new")),
        (ID_BTN_EDIT, t("list_editor.edit")),
        (ID_BTN_BROWSE, t("list_editor.browse")),
        (ID_BTN_DELETE, t("list_editor.delete")),
        (ID_BTN_UP, t("list_editor.move_up")),
        (ID_BTN_DOWN, t("list_editor.move_down")),
    ];

    let mut all_controls = vec![list, input];
    for (idx, (id, label)) in side_buttons.iter().enumerate() {
        let lbl_w = to_wide(label);
        let by = pad + (idx as i32) * (btn_h + gap);
        if let Ok(b) = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(btn_cls.as_ptr()),
                PCWSTR::from_raw(lbl_w.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
                bx,
                by,
                btn_w,
                btn_h,
                Some(&hwnd),
                Some(&HMENU(*id as isize as *mut core::ffi::c_void)),
                hinst,
                None,
            )
        } {
            all_controls.push(b);
        }
    }

    let ok_w = to_wide(t("ui.ok"));
    let cancel_w = to_wide(t("ui.cancel"));
    let foot_y = ch - pad - btn_h;
    if let Ok(b_ok) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(btn_cls.as_ptr()),
            PCWSTR::from_raw(ok_w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
            cw - pad - btn_w * 2 - gap,
            foot_y,
            btn_w,
            btn_h,
            Some(&hwnd),
            Some(&HMENU(ID_BTN_OK as isize as *mut core::ffi::c_void)),
            hinst,
            None,
        )
    } {
        all_controls.push(b_ok);
    }
    if let Ok(b_cancel) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(btn_cls.as_ptr()),
            PCWSTR::from_raw(cancel_w.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
            cw - pad - btn_w,
            foot_y,
            btn_w,
            btn_h,
            Some(&hwnd),
            Some(&HMENU(ID_BTN_CANCEL as isize as *mut core::ffi::c_void)),
            hinst,
            None,
        )
    } {
        all_controls.push(b_cancel);
    }

    for c in &all_controls {
        unsafe {
            let _ = SendMessageW(*c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }

    let items = split_patterns(initial_csv);
    for item in &items {
        lb_add(list, item);
    }
    if !items.is_empty() {
        unsafe {
            let _ = SendMessageW(list, LB_SETCURSEL, WPARAM(0), LPARAM(0));
        }
        set_edit_text(input, &items[0]);
    }

    let mut state = Box::new(EditorState {
        _hwnd: hwnd,
        dpi,
        list,
        input,
        is_folders,
        dark,
        bg_brush,
        card_brush,
        edit_brush,
        font,
        accepted: false,
        result: String::new(),
        done: false,
    });
    let state_ptr = &mut *state as *mut EditorState;
    unsafe {
        crate::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, state_ptr as isize);
        if !top_owner.is_invalid() {
            let _ = EnableWindow(top_owner, BOOL(0));
        }
        // Smooth Fluent fade-in animation (falls back to SW_SHOW if unavailable).
        if AnimateWindow(hwnd, 130, AW_BLEND).is_err() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetFocus(list);
    }

    let mut msg = MSG::default();
    let mut got_quit = false;
    loop {
        if state.done {
            break;
        }
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if ret <= 0 {
            if ret == 0 {
                got_quit = true;
            }
            break;
        }
        if unsafe { IsDialogMessageW(hwnd, &msg) }.as_bool() {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        if !top_owner.is_invalid() {
            let _ = EnableWindow(top_owner, BOOL(1));
            let _ = SetFocus(if !owner.is_invalid() { owner } else { top_owner });
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(HGDIOBJ(state.bg_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.card_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.edit_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.font.0));
        if got_quit {
            PostQuitMessage(msg.wParam.0 as i32);
        }
    }

    if state.accepted {
        Some(state.result.clone())
    } else {
        None
    }
}

unsafe extern "system" fn editor_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EditorState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = FillRect(hdc, &rc, st.bg_brush);
            // Subtle Fluent card outline around the workspace area
            let pad = scale(10, st.dpi);
            let pen = CreatePen(PS_SOLID, 1, COLORREF(if st.dark { 0x0033_3333 } else { 0x00DC_DCDC }));
            let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
            let old_b = SelectObject(hdc, HGDIOBJ(st.card_brush.0));
            let r = scale(8, st.dpi);
            let _ = RoundRect(hdc, pad, pad, rc.right - pad, rc.bottom - pad, r, r);
            SelectObject(hdc, old_b);
            SelectObject(hdc, old_p);
            let _ = DeleteObject(HGDIOBJ(pen.0));
            LRESULT(1)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let id = dis.CtlID as i32;
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(dis.hwndItem, &mut buf).max(0) as usize;
            let label = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
            let is_primary = id == ID_BTN_OK;
            let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
            let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
            draw_fluent_button(
                dis.hDC,
                &dis.rcItem,
                &label,
                is_primary,
                pressed,
                disabled,
                st.dark,
                st.font,
            );
            LRESULT(1)
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(if st.dark { 0x00F0_F0F0 } else { 0x001A_1A1A }));
            LRESULT(st.card_brush.0 as isize)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            SetBkColor(hdc, COLORREF(if st.dark { 0x002B_2B2B } else { 0x00FF_FFFF }));
            SetTextColor(hdc, COLORREF(if st.dark { 0x00F5_F5F5 } else { 0x001A_1A1A }));
            LRESULT(st.edit_brush.0 as isize)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            if vk == 0x1B /* VK_ESCAPE */ {
                st.accepted = false;
                st.done = true;
                let _ = PostMessageW(Some(&hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
            match id {
                ID_LIST => {
                    if code == LBN_SELCHANGE || code == LBN_DBLCLK {
                        let sel = SendMessageW(st.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                        if let Some(txt) = lb_get_text(st.list, sel) {
                            set_edit_text(st.input, &txt);
                        }
                        if code == LBN_DBLCLK {
                            let _ = SetFocus(st.input);
                        }
                    }
                }
                ID_BTN_NEW => {
                    let val = get_edit_text(st.input).trim().to_owned();
                    if !val.is_empty() {
                        let existing = lb_collect(st.list);
                        if !existing.iter().any(|e| e.eq_ignore_ascii_case(&val)) {
                            let idx = lb_add(st.list, &val);
                            let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM(idx as usize), LPARAM(0));
                        }
                    } else {
                        let _ = SetFocus(st.input);
                    }
                }
                ID_BTN_EDIT => {
                    let sel = SendMessageW(st.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    let val = get_edit_text(st.input).trim().to_owned();
                    if sel >= 0 && !val.is_empty() {
                        let _ = SendMessageW(st.list, LB_DELETESTRING, WPARAM(sel as usize), LPARAM(0));
                        let _ = lb_insert(st.list, sel, &val);
                        let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM(sel as usize), LPARAM(0));
                    } else {
                        let _ = SetFocus(st.input);
                    }
                }
                ID_BTN_BROWSE => {
                    let picked = if st.is_folders {
                        crate::ui::dialogs::browse_for_folders(hwnd)
                    } else {
                        crate::ui::dialogs::browse_for_files(hwnd)
                    };
                    let mut existing = lb_collect(st.list);
                    for p in picked {
                        let name = Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or(p);
                        if !name.is_empty() && !existing.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
                            let idx = lb_add(st.list, &name);
                            let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM(idx as usize), LPARAM(0));
                            set_edit_text(st.input, &name);
                            existing.push(name);
                        }
                    }
                }
                ID_BTN_DELETE => {
                    let sel = SendMessageW(st.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 {
                        let _ = SendMessageW(st.list, LB_DELETESTRING, WPARAM(sel as usize), LPARAM(0));
                        let count = SendMessageW(st.list, LB_GETCOUNT, WPARAM(0), LPARAM(0)).0;
                        if count > 0 {
                            let next = sel.min(count - 1);
                            let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM(next as usize), LPARAM(0));
                            if let Some(txt) = lb_get_text(st.list, next) {
                                set_edit_text(st.input, &txt);
                            }
                        } else {
                            set_edit_text(st.input, "");
                        }
                    }
                }
                ID_BTN_UP => {
                    let sel = SendMessageW(st.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel > 0 {
                        if let Some(txt) = lb_get_text(st.list, sel) {
                            let _ = SendMessageW(st.list, LB_DELETESTRING, WPARAM(sel as usize), LPARAM(0));
                            let _ = lb_insert(st.list, sel - 1, &txt);
                            let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM((sel - 1) as usize), LPARAM(0));
                        }
                    }
                }
                ID_BTN_DOWN => {
                    let sel = SendMessageW(st.list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    let count = SendMessageW(st.list, LB_GETCOUNT, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 && sel + 1 < count {
                        if let Some(txt) = lb_get_text(st.list, sel) {
                            let _ = SendMessageW(st.list, LB_DELETESTRING, WPARAM(sel as usize), LPARAM(0));
                            let _ = lb_insert(st.list, sel + 1, &txt);
                            let _ = SendMessageW(st.list, LB_SETCURSEL, WPARAM((sel + 1) as usize), LPARAM(0));
                        }
                    }
                }
                ID_BTN_OK => {
                    let items = lb_collect(st.list);
                    st.result = join_patterns(&items);
                    st.accepted = true;
                    st.done = true;
                }
                ID_BTN_CANCEL => {
                    st.accepted = false;
                    st.done = true;
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            st.done = true;
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_join_patterns_round_trip() {
        let items = split_patterns("*.tmp; ;*.bak;Thumbs.db;*.TMP");
        assert_eq!(items, vec!["*.tmp", "*.bak", "Thumbs.db"]);
        assert_eq!(join_patterns(&items), "*.tmp;*.bak;Thumbs.db");
    }
}
