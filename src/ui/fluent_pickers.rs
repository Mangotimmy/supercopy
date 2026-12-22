//! Windows 11 Fluent Dark/Light Popup Pickers (Calendar Date Picker & Visual Analog Clock Picker).
//!
//! Pure Win32 GDI + `DWMWCP_ROUND`, zero third-party dependencies. Replaces Windows' bright-white
//! `SysDateTimePick32` so both Settings Filter Dates and Task Scheduler Time match SuperCopy's
//! Windows 11 dark/light Fluent aesthetic seamlessly.

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse,
    EndPaint, FillRect, GetStockObject, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DRAW_TEXT_FORMAT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    FW_NORMAL, FW_SEMIBOLD, HFONT, HGDIOBJ, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;

// =================================================================================================
// Date math helpers (pure Rust, zero crates)
// =================================================================================================

fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i32, m: i32) -> i32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Day of week for `y-m-1`: 0 = Sunday, 1 = Monday, ..., 6 = Saturday (Sakamoto's algorithm).
fn first_weekday_of_month(y: i32, m: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y_adj = if m < 3 { y - 1 } else { y };
    (y_adj + y_adj / 4 - y_adj / 100 + y_adj / 400 + T[(m - 1).clamp(0, 11) as usize] + 1)
        .rem_euclid(7)
}

fn today_ymd() -> (i32, i32, i32) {
    let st = unsafe { GetLocalTime() };
    (st.wYear as i32, st.wMonth as i32, st.wDay as i32)
}

fn parse_ymd(s: &str) -> Option<(i32, i32, i32)> {
    let parts: Vec<i32> = s.trim().split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3
        && (1970..=2100).contains(&parts[0])
        && (1..=12).contains(&parts[1])
        && (1..=days_in_month(parts[0], parts[1])).contains(&parts[2])
    {
        Some((parts[0], parts[1], parts[2]))
    } else {
        None
    }
}

fn parse_hhmm(s: &str) -> (i32, i32) {
    let mut it = s.trim().split(':');
    let h = it
        .next()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(2)
        .clamp(0, 23);
    let m = it
        .next()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(0)
        .clamp(0, 59);
    (h, m)
}

unsafe fn make_font(dpi: u32, dip: i32, bold: bool) -> HFONT {
    let h = -((dip * dpi as i32) / 96);
    let face = to_wide(crate::ui::theme::resolve_installed_ui_font());
    CreateFontW(
        h,
        0,
        0,
        0,
        if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR::from_raw(face.as_ptr()),
    )
}

unsafe fn apply_round_corners(hwnd: HWND, dark: bool) {
    let d: BOOL = BOOL(if dark { 1 } else { 0 });
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWINDOWATTRIBUTE(20),
        &d as *const _ as *const c_void,
        std::mem::size_of::<BOOL>() as u32,
    );
    let pref: u32 = 2; // DWMWCP_ROUND
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWINDOWATTRIBUTE(33),
        &pref as *const _ as *const c_void,
        std::mem::size_of::<u32>() as u32,
    );
}

fn clamp_popup_pos(anchor: RECT, w: i32, h: i32) -> (i32, i32) {
    let mut work = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    let mut x = anchor.left;
    let mut y = anchor.bottom + 4;
    if work.right > work.left && work.bottom > work.top {
        if x + w > work.right - 8 {
            x = (work.right - w - 8).max(work.left + 8);
        }
        if y + h > work.bottom - 8 {
            y = (anchor.top - h - 4).max(work.top + 8);
        }
        x = x.max(work.left + 8);
        y = y.max(work.top + 8);
    }
    (x, y)
}

fn pt_in(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

// =================================================================================================
// 1. Fluent Dark/Light Calendar Date Picker Popup
// =================================================================================================

struct CalendarState {
    dark: bool,
    dpi: u32,
    view_year: i32,
    view_month: i32,
    selected: Option<(i32, i32, i32)>,
    today: (i32, i32, i32),
    hover_day: i32,
    hover_btn: i32, // 0=none, 1=prev, 2=next, 3=today, 4=clear
    font: HFONT,
    bold_font: HFONT,
    small_font: HFONT,
    result: Option<String>,
    done: bool,
}

impl CalendarState {
    fn px(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32) / 96
    }

    fn prev_rect(&self) -> RECT {
        RECT {
            left: self.px(12),
            top: self.px(12),
            right: self.px(40),
            bottom: self.px(40),
        }
    }

    fn next_rect(&self) -> RECT {
        RECT {
            left: self.px(236),
            top: self.px(12),
            right: self.px(264),
            bottom: self.px(40),
        }
    }

    fn today_btn_rect(&self) -> RECT {
        RECT {
            left: self.px(14),
            top: self.px(268),
            right: self.px(132),
            bottom: self.px(298),
        }
    }

    fn clear_btn_rect(&self) -> RECT {
        RECT {
            left: self.px(144),
            top: self.px(268),
            right: self.px(262),
            bottom: self.px(298),
        }
    }

    fn day_cell_rect(&self, row: i32, col: i32) -> RECT {
        let cell_w = self.px(36);
        let cell_h = self.px(32);
        let ox = self.px(12) + col * cell_w;
        let oy = self.px(70) + row * cell_h;
        RECT {
            left: ox + self.px(2),
            top: oy + self.px(2),
            right: ox + cell_w - self.px(2),
            bottom: oy + cell_h - self.px(2),
        }
    }

    fn hit_day(&self, x: i32, y: i32) -> i32 {
        let first = first_weekday_of_month(self.view_year, self.view_month);
        let dim = days_in_month(self.view_year, self.view_month);
        for d in 1..=dim {
            let slot = first + (d - 1);
            let r = self.day_cell_rect(slot / 7, slot % 7);
            if pt_in(r, x, y) {
                return d;
            }
        }
        0
    }
}

unsafe extern "system" fn calendar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        crate::ui::ffi_safety::set_window_long_ptr(
            hwnd,
            GWLP_USERDATA,
            cs.lpCreateParams as isize,
        );
        return LRESULT(0);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CalendarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                st.done = true;
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                st.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let new_btn = if pt_in(st.prev_rect(), x, y) {
                1
            } else if pt_in(st.next_rect(), x, y) {
                2
            } else if pt_in(st.today_btn_rect(), x, y) {
                3
            } else if pt_in(st.clear_btn_rect(), x, y) {
                4
            } else {
                0
            };
            let new_day = if new_btn == 0 { st.hit_day(x, y) } else { 0 };
            if new_btn != st.hover_btn || new_day != st.hover_day {
                st.hover_btn = new_btn;
                st.hover_day = new_day;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if pt_in(st.prev_rect(), x, y) {
                st.view_month -= 1;
                if st.view_month < 1 {
                    st.view_month = 12;
                    st.view_year -= 1;
                }
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if pt_in(st.next_rect(), x, y) {
                st.view_month += 1;
                if st.view_month > 12 {
                    st.view_month = 1;
                    st.view_year += 1;
                }
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if pt_in(st.today_btn_rect(), x, y) {
                let (ty, tm, td) = st.today;
                st.result = Some(format!("{ty:04}-{tm:02}-{td:02}"));
                st.done = true;
                let _ = DestroyWindow(hwnd);
            } else if pt_in(st.clear_btn_rect(), x, y) {
                st.result = Some(String::new());
                st.done = true;
                let _ = DestroyWindow(hwnd);
            } else {
                let d = st.hit_day(x, y);
                if d > 0 {
                    st.result = Some(format!("{:04}-{:02}-{:02}", st.view_year, st.view_month, d));
                    st.done = true;
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);

            let bg_col = if st.dark { COLORREF(0x0024_2424) } else { COLORREF(0x00FA_FAFA) };
            let border_col = if st.dark { COLORREF(0x0045_4545) } else { COLORREF(0x00D0_D0D0) };
            let hover_col = if st.dark { COLORREF(0x0038_3838) } else { COLORREF(0x00E8_E8E8) };
            let btn_col = if st.dark { COLORREF(0x0030_3030) } else { COLORREF(0x00F0_F0F0) };
            let accent_col = COLORREF(0x00E5_9E4C); // Windows 11 Fluent Sky Blue (BGR for #4C9EE5)
            let txt_pri = if st.dark { COLORREF(0x00F3_F3F3) } else { COLORREF(0x001A_1A1A) };
            let txt_sec = if st.dark { COLORREF(0x00A0_A0A0) } else { COLORREF(0x0066_6666) };
            let txt_on_accent = COLORREF(0x0010_1010);

            let bg_br = CreateSolidBrush(bg_col);
            FillRect(dc, &rc, bg_br);
            let _ = DeleteObject(HGDIOBJ(bg_br.0));

            // Outer border
            let border_pen = CreatePen(PS_SOLID, st.px(1).max(1), border_col);
            let null_br = GetStockObject(windows::Win32::Graphics::Gdi::NULL_BRUSH);
            let old_p = SelectObject(dc, HGDIOBJ(border_pen.0));
            let old_b = SelectObject(dc, null_br);
            let _ = RoundRect(dc, rc.left, rc.top, rc.right, rc.bottom, st.px(8), st.px(8));
            SelectObject(dc, old_p);
            SelectObject(dc, old_b);
            let _ = DeleteObject(HGDIOBJ(border_pen.0));

            SetBkMode(dc, TRANSPARENT);
            let fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);

            // Prev / Next month buttons
            for (idx, r, sym) in [(1, st.prev_rect(), "◀"), (2, st.next_rect(), "▶")] {
                if st.hover_btn == idx {
                    let br = CreateSolidBrush(hover_col);
                    let ob = SelectObject(dc, HGDIOBJ(br.0));
                    let op = SelectObject(dc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(6), st.px(6));
                    SelectObject(dc, ob);
                    SelectObject(dc, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                }
                let of = SelectObject(dc, HGDIOBJ(st.small_font.0));
                SetTextColor(dc, txt_pri);
                let mut w = to_wide(sym);
                let mut rr = r;
                DrawTextW(dc, &mut w, &mut rr, fmt);
                SelectObject(dc, of);
            }

            // Month-Year title
            {
                let of = SelectObject(dc, HGDIOBJ(st.bold_font.0));
                SetTextColor(dc, txt_pri);
                let year_s = st.view_year.to_string();
                let month_s = st.view_month.to_string();
                let mut title = to_wide(&crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("picker.month_year"),
                    &[&year_s, &month_s],
                ));
                let mut tr = RECT {
                    left: st.px(44),
                    top: self_px(st.dpi, 12),
                    right: st.px(232),
                    bottom: st.px(40),
                };
                DrawTextW(dc, &mut title, &mut tr, fmt);
                SelectObject(dc, of);
            }

            // Weekday headers
            {
                let of = SelectObject(dc, HGDIOBJ(st.small_font.0));
                SetTextColor(dc, txt_sec);
                let cell_w = st.px(36);
                let weekdays = [
                    crate::ui::i18n::tf("picker.wd.sun"),
                    crate::ui::i18n::tf("picker.wd.mon"),
                    crate::ui::i18n::tf("picker.wd.tue"),
                    crate::ui::i18n::tf("picker.wd.wed"),
                    crate::ui::i18n::tf("picker.wd.thu"),
                    crate::ui::i18n::tf("picker.wd.fri"),
                    crate::ui::i18n::tf("picker.wd.sat"),
                ];
                for (col, wd) in weekdays.iter().enumerate() {
                    let mut wr = RECT {
                        left: st.px(12) + (col as i32) * cell_w,
                        top: st.px(44),
                        right: st.px(12) + ((col as i32) + 1) * cell_w,
                        bottom: st.px(66),
                    };
                    let mut w = to_wide(wd);
                    DrawTextW(dc, &mut w, &mut wr, fmt);
                }
                SelectObject(dc, of);
            }

            // Day grid
            let first = first_weekday_of_month(st.view_year, st.view_month);
            let dim = days_in_month(st.view_year, st.view_month);
            let of = SelectObject(dc, HGDIOBJ(st.font.0));
            for d in 1..=dim {
                let slot = first + (d - 1);
                let r = st.day_cell_rect(slot / 7, slot % 7);
                let is_sel = st.selected == Some((st.view_year, st.view_month, d));
                let is_today = st.today == (st.view_year, st.view_month, d);
                let is_hov = st.hover_day == d;

                if is_sel {
                    let br = CreateSolidBrush(accent_col);
                    let ob = SelectObject(dc, HGDIOBJ(br.0));
                    let op = SelectObject(dc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(14), st.px(14));
                    SelectObject(dc, ob);
                    SelectObject(dc, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                } else if is_hov || is_today {
                    let br = CreateSolidBrush(if is_hov { hover_col } else { bg_col });
                    let pen = CreatePen(
                        PS_SOLID,
                        st.px(1).max(1),
                        if is_today { accent_col } else { hover_col },
                    );
                    let ob = SelectObject(dc, HGDIOBJ(br.0));
                    let op = SelectObject(dc, HGDIOBJ(pen.0));
                    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(14), st.px(14));
                    SelectObject(dc, ob);
                    SelectObject(dc, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                    let _ = DeleteObject(HGDIOBJ(pen.0));
                }

                SetTextColor(dc, if is_sel { txt_on_accent } else { txt_pri });
                let mut dw = to_wide(&d.to_string());
                let mut dr = r;
                DrawTextW(dc, &mut dw, &mut dr, fmt);
            }
            SelectObject(dc, of);

            // Footer buttons (Today & Clear)
            for (idx, r, label) in [
                (3, st.today_btn_rect(), crate::ui::i18n::tf("picker.today")),
                (4, st.clear_btn_rect(), crate::ui::i18n::tf("picker.clear_date")),
            ] {
                let fill = if st.hover_btn == idx { hover_col } else { btn_col };
                let br = CreateSolidBrush(fill);
                let pen = CreatePen(PS_SOLID, st.px(1).max(1), border_col);
                let ob = SelectObject(dc, HGDIOBJ(br.0));
                let op = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(6), st.px(6));
                SelectObject(dc, ob);
                SelectObject(dc, op);
                let _ = DeleteObject(HGDIOBJ(br.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));

                let of2 = SelectObject(dc, HGDIOBJ(st.font.0));
                SetTextColor(dc, txt_pri);
                let mut lw = to_wide(label);
                let mut lr = r;
                DrawTextW(dc, &mut lw, &mut lr, fmt);
                SelectObject(dc, of2);
            }

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            st.done = true;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn self_px(dpi: u32, dip: i32) -> i32 {
    (dip * dpi as i32) / 96
}

/// Shows a Windows 11 Dark/Light Fluent Calendar popup anchored below `anchor_rect`.
/// Returns `Some("YYYY-MM-DD")` when a date is chosen, `Some("")` when cleared, or `None` if cancelled.
pub fn show_fluent_calendar_popup(
    owner: HWND,
    anchor_rect: RECT,
    initial_ymd: &str,
    dpi: u32,
    is_dark: bool,
) -> Option<String> {
    let eff_dpi = if dpi == 0 { 96 } else { dpi };
    let today = today_ymd();
    let parsed = parse_ymd(initial_ymd);
    let (vy, vm) = parsed.map(|(y, m, _)| (y, m)).unwrap_or((today.0, today.1));

    unsafe {
        let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let cls = to_wide("SuperCopyFluentCalPopup");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(calendar_wnd_proc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR::from_raw(cls.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let mut state = Box::new(CalendarState {
            dark: is_dark,
            dpi: eff_dpi,
            view_year: vy,
            view_month: vm,
            selected: parsed,
            today,
            hover_day: 0,
            hover_btn: 0,
            font: make_font(eff_dpi, 13, false),
            bold_font: make_font(eff_dpi, 14, true),
            small_font: make_font(eff_dpi, 12, false),
            result: None,
            done: false,
        });

        let w = state.px(276);
        let h = state.px(312);
        let (x, y) = clamp_popup_pos(anchor_rect, w, h);
        let ptr: *mut CalendarState = &mut *state;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR::from_raw(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h,
            owner,
            None,
            inst,
            Some(ptr as *const c_void),
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            return None;
        }
        apply_round_corners(hwnd, is_dark);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        let mut got_quit = false;
        loop {
            if state.done {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                if ret == 0 {
                    got_quit = true;
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        if got_quit {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
        }
        let _ = DeleteObject(HGDIOBJ(state.font.0));
        let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
        let _ = DeleteObject(HGDIOBJ(state.small_font.0));
        state.result.take()
    }
}

// =================================================================================================
// 2. Fluent Dark/Light Visual Analog + Digital Clock Picker Popup
// =================================================================================================

struct ClockState {
    dark: bool,
    dpi: u32,
    hour: i32,
    minute: i32,
    selecting_minute: bool,
    dragging: bool,
    hover_btn: i32, // 0=none, 1=hour_tile, 2=min_tile, 10..14=presets, 20=cancel, 21=ok
    font: HFONT,
    bold_font: HFONT,
    big_font: HFONT,
    small_font: HFONT,
    result: Option<String>,
    done: bool,
}

const CLOCK_PRESETS: &[(i32, i32, &str)] = &[
    (0, 0, "00:00"),
    (2, 0, "02:00"),
    (4, 0, "04:00"),
    (12, 0, "12:00"),
    (22, 0, "22:00"),
];

impl ClockState {
    fn px(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32) / 96
    }

    fn hour_tile_rect(&self) -> RECT {
        RECT {
            left: self.px(54),
            top: self.px(16),
            right: self.px(126),
            bottom: self.px(66),
        }
    }

    fn min_tile_rect(&self) -> RECT {
        RECT {
            left: self.px(154),
            top: self.px(16),
            right: self.px(226),
            bottom: self.px(66),
        }
    }

    fn dial_center(&self) -> (i32, i32, i32) {
        (self.px(140), self.px(178), self.px(96))
    }

    fn preset_rect(&self, idx: usize) -> RECT {
        let w = self.px(48);
        let gap = self.px(5);
        let x = self.px(12) + (idx as i32) * (w + gap);
        RECT {
            left: x,
            top: self.px(292),
            right: x + w,
            bottom: self.px(318),
        }
    }

    fn cancel_rect(&self) -> RECT {
        RECT {
            left: self.px(14),
            top: self.px(332),
            right: self.px(134),
            bottom: self.px(364),
        }
    }

    fn ok_rect(&self) -> RECT {
        RECT {
            left: self.px(146),
            top: self.px(332),
            right: self.px(266),
            bottom: self.px(364),
        }
    }

    fn update_from_dial_point(&mut self, x: i32, y: i32) -> bool {
        let (cx, cy, radius) = self.dial_center();
        let dx = (x - cx) as f64;
        let dy = (y - cy) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > (radius as f64) * 1.15 {
            return false;
        }
        // Angle clockwise from 12 o'clock (0..2*PI)
        let mut ang = dx.atan2(-dy);
        if ang < 0.0 {
            ang += std::f64::consts::TAU;
        }
        if !self.selecting_minute {
            let sector = ((ang / std::f64::consts::TAU) * 12.0).round() as i32 % 12;
            let inner = dist < (radius as f64) * 0.62;
            self.hour = if inner {
                if sector == 0 { 0 } else { sector + 12 }
            } else {
                if sector == 0 { 12 } else { sector }
            };
        } else {
            let m = ((ang / std::f64::consts::TAU) * 60.0).round() as i32 % 60;
            self.minute = m;
        }
        true
    }
}

unsafe extern "system" fn clock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        crate::ui::ffi_safety::set_window_long_ptr(
            hwnd,
            GWLP_USERDATA,
            cs.lpCreateParams as isize,
        );
        return LRESULT(0);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ClockState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                st.done = true;
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                st.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                st.result = Some(format!("{:02}:{:02}", st.hour, st.minute));
                st.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if st.dragging {
                if st.update_from_dial_point(x, y) {
                    let _ = InvalidateRect(hwnd, None, BOOL(0));
                }
                return LRESULT(0);
            }
            let mut nb = 0;
            if pt_in(st.hour_tile_rect(), x, y) {
                nb = 1;
            } else if pt_in(st.min_tile_rect(), x, y) {
                nb = 2;
            } else if pt_in(st.cancel_rect(), x, y) {
                nb = 20;
            } else if pt_in(st.ok_rect(), x, y) {
                nb = 21;
            } else {
                for i in 0..CLOCK_PRESETS.len() {
                    if pt_in(st.preset_rect(i), x, y) {
                        nb = 10 + i as i32;
                        break;
                    }
                }
            }
            if nb != st.hover_btn {
                st.hover_btn = nb;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if pt_in(st.hour_tile_rect(), x, y) {
                st.selecting_minute = false;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if pt_in(st.min_tile_rect(), x, y) {
                st.selecting_minute = true;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if pt_in(st.cancel_rect(), x, y) {
                st.done = true;
                let _ = DestroyWindow(hwnd);
            } else if pt_in(st.ok_rect(), x, y) {
                st.result = Some(format!("{:02}:{:02}", st.hour, st.minute));
                st.done = true;
                let _ = DestroyWindow(hwnd);
            } else {
                let mut hit_preset = false;
                for (i, (ph, pm, _)) in CLOCK_PRESETS.iter().enumerate() {
                    if pt_in(st.preset_rect(i), x, y) {
                        st.hour = *ph;
                        st.minute = *pm;
                        hit_preset = true;
                        let _ = InvalidateRect(hwnd, None, BOOL(0));
                        break;
                    }
                }
                if !hit_preset && st.update_from_dial_point(x, y) {
                    st.dragging = true;
                    SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, BOOL(0));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                let _ = ReleaseCapture();
                if !st.selecting_minute {
                    st.selecting_minute = true;
                    let _ = InvalidateRect(hwnd, None, BOOL(0));
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);

            let bg_col = if st.dark { COLORREF(0x0024_2424) } else { COLORREF(0x00FA_FAFA) };
            let dial_col = if st.dark { COLORREF(0x001B_1B1B) } else { COLORREF(0x00EE_EEEE) };
            let border_col = if st.dark { COLORREF(0x0045_4545) } else { COLORREF(0x00D0_D0D0) };
            let btn_col = if st.dark { COLORREF(0x0030_3030) } else { COLORREF(0x00F0_F0F0) };
            let hover_col = if st.dark { COLORREF(0x003C_3C3C) } else { COLORREF(0x00E4_E4E4) };
            let accent_col = COLORREF(0x00E5_9E4C); // Sky Blue Accent
            let accent_dim = if st.dark { COLORREF(0x004A_351E) } else { COLORREF(0x00F8_E8D4) };
            let txt_pri = if st.dark { COLORREF(0x00F3_F3F3) } else { COLORREF(0x001A_1A1A) };
            let txt_sec = if st.dark { COLORREF(0x009E_9E9E) } else { COLORREF(0x0066_6666) };
            let txt_on_accent = COLORREF(0x0010_1010);

            let bg_br = CreateSolidBrush(bg_col);
            FillRect(dc, &rc, bg_br);
            let _ = DeleteObject(HGDIOBJ(bg_br.0));

            // Outer border
            let bp = CreatePen(PS_SOLID, st.px(1).max(1), border_col);
            let ob = SelectObject(dc, GetStockObject(windows::Win32::Graphics::Gdi::NULL_BRUSH));
            let op = SelectObject(dc, HGDIOBJ(bp.0));
            let _ = RoundRect(dc, rc.left, rc.top, rc.right, rc.bottom, st.px(8), st.px(8));
            SelectObject(dc, ob);
            SelectObject(dc, op);
            let _ = DeleteObject(HGDIOBJ(bp.0));

            SetBkMode(dc, TRANSPARENT);
            let fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);

            // Digital readout tiles: [HH] : [MM]
            for (is_min, r, val, active) in [
                (false, st.hour_tile_rect(), format!("{:02}", st.hour), !st.selecting_minute),
                (true, st.min_tile_rect(), format!("{:02}", st.minute), st.selecting_minute),
            ] {
                let fill = if active {
                    accent_dim
                } else if (st.hover_btn == 1 && !is_min) || (st.hover_btn == 2 && is_min) {
                    hover_col
                } else {
                    btn_col
                };
                let bcol = if active { accent_col } else { border_col };
                let br = CreateSolidBrush(fill);
                let pen = CreatePen(PS_SOLID, st.px(1).max(1), bcol);
                let ob2 = SelectObject(dc, HGDIOBJ(br.0));
                let op2 = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(8), st.px(8));
                SelectObject(dc, ob2);
                SelectObject(dc, op2);
                let _ = DeleteObject(HGDIOBJ(br.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));

                let of = SelectObject(dc, HGDIOBJ(st.big_font.0));
                SetTextColor(dc, if active { accent_col } else { txt_pri });
                let mut w = to_wide(&val);
                let mut rr = r;
                DrawTextW(dc, &mut w, &mut rr, fmt);
                SelectObject(dc, of);
            }
            // Colon ":"
            {
                let of = SelectObject(dc, HGDIOBJ(st.big_font.0));
                SetTextColor(dc, txt_sec);
                let mut cw = to_wide(":");
                let mut cr = RECT {
                    left: st.px(126),
                    top: st.px(14),
                    right: st.px(154),
                    bottom: st.px(64),
                };
                DrawTextW(dc, &mut cw, &mut cr, fmt);
                SelectObject(dc, of);
            }

            // Visual Analog Clock Face
            let (cx, cy, radius) = st.dial_center();
            {
                let dbr = CreateSolidBrush(dial_col);
                let dpen = CreatePen(PS_SOLID, st.px(1).max(1), border_col);
                let ob3 = SelectObject(dc, HGDIOBJ(dbr.0));
                let op3 = SelectObject(dc, HGDIOBJ(dpen.0));
                let _ = Ellipse(dc, cx - radius, cy - radius, cx + radius, cy + radius);
                SelectObject(dc, ob3);
                SelectObject(dc, op3);
                let _ = DeleteObject(HGDIOBJ(dbr.0));
                let _ = DeleteObject(HGDIOBJ(dpen.0));
            }

            // Compute hand angle & length
            let (hand_angle, hand_r) = if !st.selecting_minute {
                let inner = st.hour == 0 || st.hour > 12;
                let h12 = st.hour % 12;
                let ang = (h12 as f64 / 12.0) * std::f64::consts::TAU;
                let r = if inner {
                    (radius as f64 * 0.50) as i32
                } else {
                    (radius as f64 * 0.78) as i32
                };
                (ang, r)
            } else {
                let ang = (st.minute as f64 / 60.0) * std::f64::consts::TAU;
                (ang, (radius as f64 * 0.78) as i32)
            };
            let hx = cx + (hand_angle.sin() * hand_r as f64).round() as i32;
            let hy = cy - (hand_angle.cos() * hand_r as f64).round() as i32;

            // Clock hand line + tip circle + center dot
            {
                let hpen = CreatePen(PS_SOLID, st.px(2).max(2), accent_col);
                let op4 = SelectObject(dc, HGDIOBJ(hpen.0));
                let mut old_pt = POINT::default();
                let _ = MoveToEx(dc, cx, cy, Some(&mut old_pt));
                let _ = LineTo(dc, hx, hy);
                SelectObject(dc, op4);
                let _ = DeleteObject(HGDIOBJ(hpen.0));

                let abr = CreateSolidBrush(accent_col);
                let ob4 = SelectObject(dc, HGDIOBJ(abr.0));
                let op5 = SelectObject(dc, GetStockObject(NULL_PEN));
                let tip_r = st.px(14);
                let _ = Ellipse(dc, hx - tip_r, hy - tip_r, hx + tip_r, hy + tip_r);
                let ctr_r = st.px(4);
                let _ = Ellipse(dc, cx - ctr_r, cy - ctr_r, cx + ctr_r, cy + ctr_r);
                SelectObject(dc, ob4);
                SelectObject(dc, op5);
                let _ = DeleteObject(HGDIOBJ(abr.0));
            }

            // Dial numbers
            if !st.selecting_minute {
                // Outer 1..12
                let of = SelectObject(dc, HGDIOBJ(st.font.0));
                let outer_r = radius as f64 * 0.78;
                for h in 1..=12 {
                    let ang = ((h % 12) as f64 / 12.0) * std::f64::consts::TAU;
                    let nx = cx + (ang.sin() * outer_r).round() as i32;
                    let ny = cy - (ang.cos() * outer_r).round() as i32;
                    let selected = st.hour == h;
                    SetTextColor(dc, if selected { txt_on_accent } else { txt_pri });
                    let mut nw = to_wide(&h.to_string());
                    let mut nr = RECT {
                        left: nx - st.px(14),
                        top: ny - st.px(12),
                        right: nx + st.px(14),
                        bottom: ny + st.px(12),
                    };
                    DrawTextW(dc, &mut nw, &mut nr, fmt);
                }
                // Inner 13..23, 00
                let _ = SelectObject(dc, HGDIOBJ(st.small_font.0));
                let inner_r = radius as f64 * 0.50;
                for i in 0..12 {
                    let val = if i == 0 { 0 } else { i + 12 };
                    let ang = (i as f64 / 12.0) * std::f64::consts::TAU;
                    let nx = cx + (ang.sin() * inner_r).round() as i32;
                    let ny = cy - (ang.cos() * inner_r).round() as i32;
                    let selected = st.hour == val;
                    SetTextColor(dc, if selected { txt_on_accent } else { txt_sec });
                    let mut nw = to_wide(&format!("{val:02}"));
                    let mut nr = RECT {
                        left: nx - st.px(14),
                        top: ny - st.px(10),
                        right: nx + st.px(14),
                        bottom: ny + st.px(10),
                    };
                    DrawTextW(dc, &mut nw, &mut nr, fmt);
                }
                SelectObject(dc, of);
            } else {
                // Minutes 00, 05, ..., 55
                let of = SelectObject(dc, HGDIOBJ(st.font.0));
                let outer_r = radius as f64 * 0.78;
                for i in 0..12 {
                    let val = i * 5;
                    let ang = (i as f64 / 12.0) * std::f64::consts::TAU;
                    let nx = cx + (ang.sin() * outer_r).round() as i32;
                    let ny = cy - (ang.cos() * outer_r).round() as i32;
                    let selected = st.minute == val;
                    SetTextColor(dc, if selected { txt_on_accent } else { txt_pri });
                    let mut nw = to_wide(&format!("{val:02}"));
                    let mut nr = RECT {
                        left: nx - st.px(14),
                        top: ny - st.px(12),
                        right: nx + st.px(14),
                        bottom: ny + st.px(12),
                    };
                    DrawTextW(dc, &mut nw, &mut nr, fmt);
                }
                SelectObject(dc, of);
            }

            // Quick preset pills
            let of_s = SelectObject(dc, HGDIOBJ(st.small_font.0));
            for (i, (_, _, lbl)) in CLOCK_PRESETS.iter().enumerate() {
                let r = st.preset_rect(i);
                let fill = if st.hover_btn == 10 + i as i32 { hover_col } else { btn_col };
                let br = CreateSolidBrush(fill);
                let pen = CreatePen(PS_SOLID, st.px(1).max(1), border_col);
                let ob5 = SelectObject(dc, HGDIOBJ(br.0));
                let op6 = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(6), st.px(6));
                SelectObject(dc, ob5);
                SelectObject(dc, op6);
                let _ = DeleteObject(HGDIOBJ(br.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));
                SetTextColor(dc, txt_pri);
                let mut lw = to_wide(lbl);
                let mut lr = r;
                DrawTextW(dc, &mut lw, &mut lr, fmt);
            }
            SelectObject(dc, of_s);

            // Cancel & OK buttons
            for (id, r, label, is_ok) in [
                (20, st.cancel_rect(), crate::ui::i18n::tf("picker.cancel"), false),
                (21, st.ok_rect(), crate::ui::i18n::tf("picker.ok"), true),
            ] {
                let fill = if is_ok {
                    accent_col
                } else if st.hover_btn == id {
                    hover_col
                } else {
                    btn_col
                };
                let bcol = if is_ok { accent_col } else { border_col };
                let br = CreateSolidBrush(fill);
                let pen = CreatePen(PS_SOLID, st.px(1).max(1), bcol);
                let ob6 = SelectObject(dc, HGDIOBJ(br.0));
                let op7 = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, st.px(6), st.px(6));
                SelectObject(dc, ob6);
                SelectObject(dc, op7);
                let _ = DeleteObject(HGDIOBJ(br.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));

                let of3 = SelectObject(dc, HGDIOBJ(if is_ok { st.bold_font.0 } else { st.font.0 }));
                SetTextColor(dc, if is_ok { txt_on_accent } else { txt_pri });
                let mut lw = to_wide(label);
                let mut lr = r;
                DrawTextW(dc, &mut lw, &mut lr, fmt);
                SelectObject(dc, of3);
            }

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            st.done = true;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Shows a Windows 11 Dark/Light Visual Analog + Digital Clock popup anchored below `anchor_rect`.
/// Returns `Some("HH:MM")` when confirmed, or `None` if cancelled.
pub fn show_fluent_clock_popup(
    owner: HWND,
    anchor_rect: RECT,
    initial_hhmm: &str,
    dpi: u32,
    is_dark: bool,
) -> Option<String> {
    let eff_dpi = if dpi == 0 { 96 } else { dpi };
    let (h, m) = parse_hhmm(initial_hhmm);

    unsafe {
        let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let cls = to_wide("SuperCopyFluentClockPopup");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(clock_wnd_proc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR::from_raw(cls.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let mut state = Box::new(ClockState {
            dark: is_dark,
            dpi: eff_dpi,
            hour: h,
            minute: m,
            selecting_minute: false,
            dragging: false,
            hover_btn: 0,
            font: make_font(eff_dpi, 13, false),
            bold_font: make_font(eff_dpi, 13, true),
            big_font: make_font(eff_dpi, 28, true),
            small_font: make_font(eff_dpi, 11, false),
            result: None,
            done: false,
        });

        let w = state.px(280);
        let h_px = state.px(378);
        let (x, y) = clamp_popup_pos(anchor_rect, w, h_px);
        let ptr: *mut ClockState = &mut *state;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR::from_raw(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h_px,
            owner,
            None,
            inst,
            Some(ptr as *const c_void),
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            return None;
        }
        apply_round_corners(hwnd, is_dark);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        let mut got_quit = false;
        loop {
            if state.done {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                if ret == 0 {
                    got_quit = true;
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        if got_quit {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
        }
        let _ = DeleteObject(HGDIOBJ(state.font.0));
        let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
        let _ = DeleteObject(HGDIOBJ(state.big_font.0));
        let _ = DeleteObject(HGDIOBJ(state.small_font.0));
        state.result.take()
    }
}
