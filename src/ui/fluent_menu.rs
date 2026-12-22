//! Native Windows 11 Fluent Context Menu (`MenuFlyout`) — pure Rust + Win32 + Direct2D.
//!
//! Replaces classic Win32 `TrackPopupMenu` across SuperCopy with an elevated Fluent flyout:
//! - Windows 11 native rounded corners (`DWMWCP_ROUND`), dark/light mode, and subtle elevation border
//!   (guarded by `query_windows_build() >= 22000` for Win7 SP1–Win10 safety).
//! - Direct2D anti-aliased rendering via `dark_controls::with_d2d_dc` (strictly 3-mode compliant:
//!   `D2D1_RENDER_TARGET_TYPE_SOFTWARE` in `ComputeMode::Cpu`, `DEFAULT` in `Gpu`/`Hybrid`).
//! - Dynamic text measurement across all 6 languages at 100%–250% DPI with zero clipping.
//! - Crisp vector icons, rounded hover highlight pills, danger item styling, checkmark support,
//!   monitor work-area flipping/clamping, smooth 100 ms pop-in animation (respecting `reduced_motion`),
//!   and full keyboard navigation (`Up`/`Down`/`Home`/`End`/`Enter`/`Space`/`Esc`).

use std::sync::Once;
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, ID2D1StrokeStyle, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, RoundRect, SelectObject,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    FF_SWISS, FW_NORMAL, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;
use crate::ui::dark_controls::{
    d2d_color_from_colorref, d2d_draw_text_family, d2d_fill_rounded_rect, with_d2d_dc,
};

const FLUENT_MENU_CLASS: &str = "SuperCopyFluentMenuFlyout";
const ANIM_TIMER_ID: usize = 9001;
const ANIM_DURATION_MS: f32 = 105.0;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Vector icon rendered in the left gutter of a [`FluentMenu`] item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuIcon {
    #[default]
    None,
    Explorer,
    Copy,
    Paste,
    AddFile,
    AddFolder,
    Globe,
    Drive,
    Remove,
    Clear,
    Trash,
    Refresh,
    Rename,
    CheckAll,
    MoveLeft,
    MoveRight,
    Reset,
    Open,
    Pause,
    Play,
    Cancel,
    Settings,
    Update,
    Exit,
}

#[derive(Debug, Clone)]
enum MenuEntry {
    Item {
        id: u32,
        label: String,
        shortcut: String,
        icon: MenuIcon,
        enabled: bool,
        checked: bool,
        danger: bool,
    },
    Separator,
}

/// Builder for a Windows 11 Fluent context menu (`MenuFlyout`).
#[derive(Debug, Clone, Default)]
pub struct FluentMenu {
    entries: Vec<MenuEntry>,
}

impl FluentMenu {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Appends an actionable menu item. Automatically parses classic Win32 menu strings
    /// containing `\tShortcut` or `&` / `(&X)` mnemonics into a clean label + right-aligned
    /// shortcut hint. Use chained modifiers (`.icon`, `.enabled`, `.checked`, `.danger`,
    /// `.shortcut`) to customize the most recently appended item.
    pub fn item(mut self, id: u32, label: impl Into<String>) -> Self {
        let raw = label.into();
        let (clean_label, parsed_shortcut) = parse_win32_menu_label(&raw);
        self.entries.push(MenuEntry::Item {
            id,
            label: clean_label,
            shortcut: parsed_shortcut,
            icon: MenuIcon::None,
            enabled: true,
            checked: false,
            danger: false,
        });
        self
    }

    /// Appends a Fluent hairline separator (collapsing consecutive or leading separators).
    pub fn separator(mut self) -> Self {
        if matches!(self.entries.last(), Some(MenuEntry::Item { .. })) {
            self.entries.push(MenuEntry::Separator);
        }
        self
    }

    pub fn icon(mut self, icon: MenuIcon) -> Self {
        if let Some(MenuEntry::Item { icon: slot, .. }) = self.entries.last_mut() {
            *slot = icon;
        }
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        if let Some(MenuEntry::Item { enabled: slot, .. }) = self.entries.last_mut() {
            *slot = enabled;
        }
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        if let Some(MenuEntry::Item { checked: slot, .. }) = self.entries.last_mut() {
            *slot = checked;
        }
        self
    }

    pub fn danger(mut self, danger: bool) -> Self {
        if let Some(MenuEntry::Item { danger: slot, .. }) = self.entries.last_mut() {
            *slot = danger;
        }
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        if let Some(MenuEntry::Item { shortcut: slot, .. }) = self.entries.last_mut() {
            *slot = shortcut.into();
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        !self
            .entries
            .iter()
            .any(|e| matches!(e, MenuEntry::Item { .. }))
    }

    /// Displays the Windows 11 Fluent context menu anchored at `anchor_screen` (physical screen px)
    /// and returns the chosen command ID, or `None` if dismissed.
    pub fn show(
        mut self,
        owner: HWND,
        anchor_screen: POINT,
        is_dark: bool,
        dpi: u32,
        reduced_motion: bool,
    ) -> Option<u32> {
        while matches!(self.entries.last(), Some(MenuEntry::Separator)) {
            self.entries.pop();
        }
        if self.is_empty() {
            return None;
        }
        let dpi = if dpi == 0 { 96 } else { dpi };
        let scale = dpi as f32 / 96.0;
        let px = |dip: f32| -> i32 { (dip * scale).round() as i32 };

        let has_gutter = self.entries.iter().any(|e| match e {
            MenuEntry::Item { icon, checked, .. } => *icon != MenuIcon::None || *checked,
            MenuEntry::Separator => false,
        });
        let has_shortcut = self.entries.iter().any(|e| match e {
            MenuEntry::Item { shortcut, .. } => !shortcut.is_empty(),
            MenuEntry::Separator => false,
        });

        let (max_label_px, max_shortcut_px) = measure_menu_texts(&self.entries, dpi);
        let geom = compute_menu_geometry(
            &self.entries,
            max_label_px,
            max_shortcut_px,
            has_gutter,
            has_shortcut,
            dpi,
        );

        let work_rc = query_monitor_work_area(anchor_screen);
        let (target_x, target_y, flipped_up) =
            compute_menu_position(anchor_screen, geom.width_px, geom.height_px, work_rc, px(6.0));

        let inst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let class_w = to_wide(FLUENT_MENU_CLASS);
        register_menu_class(inst, &class_w);

        let slide_px = if reduced_motion { 0 } else { px(6.0) };
        let start_y = if flipped_up {
            target_y + slide_px
        } else {
            target_y - slide_px
        };

        let mut state = MenuPopupState {
            entries: self.entries,
            geom,
            is_dark,
            dpi,
            hovered: None,
            pressed: None,
            chosen_id: None,
            done: false,
            tracking_leave: false,
            started_at: Instant::now(),
            anim_t: if reduced_motion { 1.0 } else { 0.0 },
            target_x,
            target_y,
            start_y,
        };

        let ex_style = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED;
        let style = WS_POPUP | WS_CLIPSIBLINGS;

        let Ok(popup) = (unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR::from_raw(class_w.as_ptr()),
                PCWSTR::null(),
                style,
                target_x,
                start_y,
                state.geom.width_px,
                state.geom.height_px,
                if owner.is_invalid() { None } else { Some(&owner) },
                None,
                inst,
                Some(&mut state as *mut MenuPopupState as *const _),
            )
        }) else {
            return None;
        };

        apply_fluent_flyout_chrome(popup, is_dark);

        unsafe {
            let init_alpha = if reduced_motion { 255u8 } else { 150u8 };
            let _ = SetLayeredWindowAttributes(popup, COLORREF(0), init_alpha, LWA_ALPHA);
            let _ = ShowWindow(popup, SW_SHOW);
            let _ = SetForegroundWindow(popup);
            let _ = SetFocus(popup);
            if !reduced_motion {
                let _ = SetTimer(popup, ANIM_TIMER_ID, 16, None);
            }
        }

        // Self-contained modal message pump so `show()` returns synchronously like TrackPopupMenu.
        let mut msg = MSG::default();
        while !state.done {
            let res = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
            if res <= 0 {
                if res == 0 {
                    // Re-post WM_QUIT so the parent application loop still observes process exit.
                    unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                }
                break;
            }
            // Clicking any other window in our process dismisses the flyout cleanly.
            if msg.hwnd != popup
                && matches!(
                    msg.message,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN
                )
            {
                state.done = true;
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        unsafe {
            let _ = KillTimer(popup, ANIM_TIMER_ID);
            if IsWindow(popup).as_bool() {
                let _ = DestroyWindow(popup);
            }
            if !owner.is_invalid() && IsWindow(owner).as_bool() {
                let _ = SetFocus(owner);
            }
        }

        state.chosen_id
    }
}

/// Parses classic Win32 menu strings (e.g. `"E&xit\tAlt+F4"` or `"結束(&X)\tAlt+F4"`)
/// into `(clean_label, shortcut)` so Fluent flyouts display clean text + right-aligned shortcuts.
fn parse_win32_menu_label(raw: &str) -> (String, String) {
    let (head, shortcut) = match raw.split_once('\t') {
        Some((l, s)) => (l, s.trim().to_owned()),
        None => (raw, String::new()),
    };
    // Strip trailing/inline CJK-style "(&X)" mnemonic suffixes first.
    let mut cleaned = String::with_capacity(head.len());
    let chars: Vec<char> = head.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if i + 3 < chars.len()
            && chars[i] == '('
            && chars[i + 1] == '&'
            && chars[i + 2].is_ascii_alphanumeric()
            && chars[i + 3] == ')'
        {
            i += 4;
            continue;
        }
        if chars[i] == '&' {
            if i + 1 < chars.len() && chars[i + 1] == '&' {
                cleaned.push('&');
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        cleaned.push(chars[i]);
        i += 1;
    }
    (cleaned.trim().to_owned(), shortcut)
}

#[derive(Debug, Clone)]
struct MenuGeometry {
    width_px: i32,
    height_px: i32,
    pad_px: i32,
    gutter_px: i32,
    has_gutter: bool,
    row_tops_px: Vec<i32>,
    row_heights_px: Vec<i32>,
}

struct MenuPopupState {
    entries: Vec<MenuEntry>,
    geom: MenuGeometry,
    is_dark: bool,
    dpi: u32,
    hovered: Option<usize>,
    pressed: Option<usize>,
    chosen_id: Option<u32>,
    done: bool,
    tracking_leave: bool,
    started_at: Instant,
    anim_t: f32,
    target_x: i32,
    target_y: i32,
    start_y: i32,
}

fn compute_menu_geometry(
    entries: &[MenuEntry],
    max_label_px: i32,
    max_shortcut_px: i32,
    has_gutter: bool,
    has_shortcut: bool,
    dpi: u32,
) -> MenuGeometry {
    let scale = dpi.max(96) as f32 / 96.0;
    let px = |dip: f32| -> i32 { (dip * scale).round() as i32 };

    let pad_px = px(4.0).max(4);
    let row_h_px = px(32.0).max(28);
    let sep_h_px = px(9.0).max(7);
    let gutter_px = if has_gutter { px(28.0) } else { 0 };

    let left_pad = if has_gutter { px(10.0) } else { px(14.0) };
    let right_pad = px(16.0);
    let shortcut_gap = if has_shortcut { px(22.0) } else { 0 };

    let content_w = pad_px * 2
        + left_pad
        + gutter_px
        + max_label_px.max(px(60.0))
        + shortcut_gap
        + if has_shortcut { max_shortcut_px } else { 0 }
        + right_pad;
    let width_px = content_w.clamp(px(168.0), px(420.0));

    let mut row_tops_px = Vec::with_capacity(entries.len());
    let mut row_heights_px = Vec::with_capacity(entries.len());
    let mut y = pad_px;
    for entry in entries {
        row_tops_px.push(y);
        let h = match entry {
            MenuEntry::Item { .. } => row_h_px,
            MenuEntry::Separator => sep_h_px,
        };
        row_heights_px.push(h);
        y += h;
    }
    let height_px = y + pad_px;

    MenuGeometry {
        width_px,
        height_px,
        pad_px,
        gutter_px,
        has_gutter,
        row_tops_px,
        row_heights_px,
    }
}

/// Computes screen placement for the flyout, flipping left/up if it would cross `work_rc`.
/// Returns `(x, y, flipped_up)`.
fn compute_menu_position(
    anchor: POINT,
    width_px: i32,
    height_px: i32,
    work_rc: RECT,
    margin_px: i32,
) -> (i32, i32, bool) {
    let mut x = anchor.x;
    if x + width_px > work_rc.right - margin_px {
        x = anchor.x - width_px;
    }
    let max_x = (work_rc.right - margin_px - width_px).max(work_rc.left + margin_px);
    x = x.clamp(work_rc.left + margin_px, max_x);

    let mut y = anchor.y;
    let mut flipped_up = false;
    if y + height_px > work_rc.bottom - margin_px {
        y = anchor.y - height_px;
        flipped_up = true;
    }
    let max_y = (work_rc.bottom - margin_px - height_px).max(work_rc.top + margin_px);
    y = y.clamp(work_rc.top + margin_px, max_y);

    (x, y, flipped_up)
}

/// Returns the next enabled item index in `entries` stepping by `delta` (`+1` or `-1`),
/// wrapping cleanly and skipping separators and disabled items.
fn next_enabled_index(
    entries: &[MenuEntry],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let len = entries.len();
    if len == 0 {
        return None;
    }
    let is_enabled = |idx: usize| -> bool {
        matches!(entries[idx], MenuEntry::Item { enabled: true, .. })
    };
    let start: isize = match current {
        Some(i) => (i as isize + delta).rem_euclid(len as isize),
        None => {
            if delta >= 0 {
                0
            } else {
                (len - 1) as isize
            }
        }
    };
    for step in 0..len {
        let idx = (start + (step as isize) * delta.signum()).rem_euclid(len as isize) as usize;
        if is_enabled(idx) {
            return Some(idx);
        }
    }
    None
}

fn first_enabled_index(entries: &[MenuEntry]) -> Option<usize> {
    entries
        .iter()
        .position(|e| matches!(e, MenuEntry::Item { enabled: true, .. }))
}

fn last_enabled_index(entries: &[MenuEntry]) -> Option<usize> {
    entries
        .iter()
        .rposition(|e| matches!(e, MenuEntry::Item { enabled: true, .. }))
}

fn hit_test_row(state: &MenuPopupState, y_px: i32) -> Option<usize> {
    for (idx, (&top, &h)) in state
        .geom
        .row_tops_px
        .iter()
        .zip(state.geom.row_heights_px.iter())
        .enumerate()
    {
        if y_px >= top && y_px < top + h {
            return match state.entries[idx] {
                MenuEntry::Item { enabled: true, .. } => Some(idx),
                _ => None,
            };
        }
    }
    None
}

fn query_monitor_work_area(pt: POINT) -> RECT {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.is_invalid() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                return mi.rcWork;
            }
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

fn measure_menu_texts(entries: &[MenuEntry], dpi: u32) -> (i32, i32) {
    let scale = dpi.max(96) as f32 / 96.0;
    let font_h = -((13.5 * scale).round() as i32);
    let mut max_label = 0i32;
    let mut max_shortcut = 0i32;
    unsafe {
        let screen_dc = GetDC(HWND::default());
        if !screen_dc.is_invalid() {
            let face = to_wide(crate::ui::theme::resolve_installed_ui_font());
            let font = CreateFontW(
                font_h,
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
            let old = SelectObject(screen_dc, HGDIOBJ(font.0));
            for entry in entries {
                if let MenuEntry::Item {
                    label, shortcut, ..
                } = entry
                {
                    if !label.is_empty() {
                        let mut rc = RECT::default();
                        let mut w: Vec<u16> = label.encode_utf16().collect();
                        let _ = DrawTextW(
                            screen_dc,
                            &mut w,
                            &mut rc,
                            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                        );
                        max_label = max_label.max(rc.right - rc.left);
                    }
                    if !shortcut.is_empty() {
                        let mut rc = RECT::default();
                        let mut w: Vec<u16> = shortcut.encode_utf16().collect();
                        let _ = DrawTextW(
                            screen_dc,
                            &mut w,
                            &mut rc,
                            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                        );
                        max_shortcut = max_shortcut.max(rc.right - rc.left);
                    }
                }
            }
            let _ = SelectObject(screen_dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = ReleaseDC(HWND::default(), screen_dc);
        }
    }
    // Add slight DirectWrite width safety factor (~6%) so ClearType glyphs never clip.
    (
        ((max_label as f32) * 1.06).ceil() as i32,
        ((max_shortcut as f32) * 1.06).ceil() as i32,
    )
}

fn apply_fluent_flyout_chrome(hwnd: HWND, is_dark: bool) {
    crate::ui::main_window::update_window_dark_mode(hwnd, is_dark);
    if crate::ui::d2d_backend::query_windows_build() >= 22000 {
        unsafe {
            let corner_pref: u32 = 2; // DWMWCP_ROUND (8 DIP corners + native Win11 shadow)
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(33),
                &corner_pref as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let border_col: u32 = if is_dark { 0x0045_4545 } else { 0x00D8_D8D8 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(34), // DWMWA_BORDER_COLOR
                &border_col as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

fn register_menu_class(inst: windows::Win32::Foundation::HMODULE, class_w: &[u16]) {
    static REG: Once = Once::new();
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(fluent_menu_wnd_proc),
            hInstance: inst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR::from_raw(class_w.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });
}

unsafe extern "system" fn fluent_menu_wnd_proc(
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

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MenuPopupState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wparam.0 == ANIM_TIMER_ID => {
            let elapsed_ms = state.started_at.elapsed().as_secs_f32() * 1000.0;
            let t = (elapsed_ms / ANIM_DURATION_MS).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3); // cubic-out
            state.anim_t = eased;

            let alpha = (150.0 + 105.0 * eased).round().clamp(150.0, 255.0) as u8;
            let cur_y = state.start_y + ((state.target_y - state.start_y) as f32 * eased).round() as i32;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            let _ = SetWindowPos(
                hwnd,
                None,
                state.target_x,
                cur_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if t >= 1.0 {
                let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                state.tracking_leave = true;
            }
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let next = hit_test_row(state, y);
            if next != state.hovered {
                state.hovered = next;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            if state.hovered.is_some() || state.pressed.is_some() {
                state.hovered = None;
                state.pressed = None;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.pressed = hit_test_row(state, y);
            state.hovered = state.pressed;
            let _ = InvalidateRect(hwnd, None, BOOL(0));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = hit_test_row(state, y);
            if hit.is_some() && hit == state.pressed {
                if let Some(MenuEntry::Item {
                    id, enabled: true, ..
                }) = hit.and_then(|i| state.entries.get(i))
                {
                    state.chosen_id = Some(*id);
                    state.done = true;
                }
            }
            state.pressed = None;
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.done = true;
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                state.done = true;
            } else if vk == VK_DOWN.0 {
                state.hovered = next_enabled_index(&state.entries, state.hovered, 1);
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if vk == VK_UP.0 {
                state.hovered = next_enabled_index(&state.entries, state.hovered, -1);
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if vk == VK_HOME.0 {
                state.hovered = first_enabled_index(&state.entries);
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if vk == VK_END.0 {
                state.hovered = last_enabled_index(&state.entries);
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                if let Some(MenuEntry::Item {
                    id, enabled: true, ..
                }) = state.hovered.and_then(|i| state.entries.get(i))
                {
                    state.chosen_id = Some(*id);
                    state.done = true;
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                state.done = true;
            }
            LRESULT(0)
        }
        WM_KILLFOCUS | WM_CANCELMODE => {
            state.done = true;
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_fluent_menu(hwnd, hdc, state);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct MenuColors {
    bg: COLORREF,
    border: COLORREF,
    hover: COLORREF,
    pressed: COLORREF,
    danger_hover: COLORREF,
    text: COLORREF,
    text_muted: COLORREF,
    text_disabled: COLORREF,
    danger_text: COLORREF,
    accent: COLORREF,
    separator: COLORREF,
}

fn menu_colors(is_dark: bool) -> MenuColors {
    if is_dark {
        // Win32 COLORREF is 0x00BBGGRR
        MenuColors {
            bg: COLORREF(0x002C_2C2C),
            border: COLORREF(0x0045_4545),
            hover: COLORREF(0x003A_3A3A),
            pressed: COLORREF(0x0033_3333),
            danger_hover: COLORREF(0x0028_2444), // subtle muted crimson tint (#442428)
            text: COLORREF(0x00FF_FFFF),
            text_muted: COLORREF(0x00A8_A8A8),
            text_disabled: COLORREF(0x0072_7272),
            danger_text: COLORREF(0x00A4_99FF), // soft Fluent dark-mode danger (#FF99A4)
            accent: COLORREF(0x00FF_C24C),      // Fluent dark accent (#4CC2FF)
            separator: COLORREF(0x0040_4040),
        }
    } else {
        MenuColors {
            bg: COLORREF(0x00F9_F9F9),
            border: COLORREF(0x00D8_D8D8),
            hover: COLORREF(0x00EE_EEEE),
            pressed: COLORREF(0x00E5_E5E5),
            danger_hover: COLORREF(0x00E9_E7FD), // soft light danger tint (#FDE7E9)
            text: COLORREF(0x001B_1B1B),
            text_muted: COLORREF(0x005C_5C5C),
            text_disabled: COLORREF(0x00A6_A6A6),
            danger_text: COLORREF(0x001C_2BC4), // Fluent light danger (#C42B1C)
            accent: COLORREF(0x00BD_6C0F),      // Fluent light accent (#0F6CBD)
            separator: COLORREF(0x00E5_E5E5),
        }
    }
}

unsafe fn paint_fluent_menu(hwnd: HWND, hdc: HDC, state: &MenuPopupState) {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

    let draw_rc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };

    let d2d_ok = with_d2d_dc(mem_dc, &draw_rc, |rt, wf| {
        paint_fluent_menu_d2d(rt, wf, &draw_rc, state);
    });

    if !d2d_ok {
        paint_fluent_menu_gdi(mem_dc, &draw_rc, state);
    }

    let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    let _ = SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
    let _ = DeleteDC(mem_dc);
}

unsafe fn paint_fluent_menu_d2d(
    rt: &ID2D1DCRenderTarget,
    wf: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    rc: &RECT,
    state: &MenuPopupState,
) {
    let c = menu_colors(state.is_dark);
    let scale = state.dpi.max(96) as f32 / 96.0;
    let w = (rc.right - rc.left) as f32;
    let h = (rc.bottom - rc.top) as f32;

    let bg_col = d2d_color_from_colorref(c.bg);
    rt.Clear(Some(&bg_col));

    // On Win7–Win10 (no native DWMWA_BORDER_COLOR), draw a crisp 1px outer frame.
    if crate::ui::d2d_backend::query_windows_build() < 22000 {
        let frame = D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: w - 0.5,
            bottom: h - 0.5,
        };
        d2d_fill_rounded_rect(rt, frame, 0.0, c.bg, Some((c.border, 1.0)));
    }

    let pad = state.geom.pad_px as f32;
    let pill_rad = 4.0 * scale;
    let font_px = 13.5 * scale;
    let shortcut_px = 11.5 * scale;
    let left_pad = if state.geom.has_gutter {
        10.0 * scale
    } else {
        14.0 * scale
    };

    for (idx, entry) in state.entries.iter().enumerate() {
        let top = state.geom.row_tops_px[idx] as f32;
        let row_h = state.geom.row_heights_px[idx] as f32;

        match entry {
            MenuEntry::Separator => {
                let sy = (top + row_h * 0.5).floor() + 0.5;
                let sep_col = d2d_color_from_colorref(c.separator);
                if let Ok(br) = rt.CreateSolidColorBrush(&sep_col, None) {
                    rt.DrawLine(
                        D2D_POINT_2F { x: pad + 8.0 * scale, y: sy },
                        D2D_POINT_2F {
                            x: w - pad - 8.0 * scale,
                            y: sy,
                        },
                        &br,
                        1.0,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
            }
            MenuEntry::Item {
                label,
                shortcut,
                icon,
                enabled,
                checked,
                danger,
                ..
            } => {
                let is_hovered = *enabled && state.hovered == Some(idx);
                let is_pressed = *enabled && state.pressed == Some(idx);

                let pill_rc = D2D_RECT_F {
                    left: pad,
                    top: top + 1.0,
                    right: w - pad,
                    bottom: top + row_h - 1.0,
                };

                if is_pressed || is_hovered {
                    let fill = if *danger {
                        c.danger_hover
                    } else if is_pressed {
                        c.pressed
                    } else {
                        c.hover
                    };
                    d2d_fill_rounded_rect(rt, pill_rc, pill_rad, fill, None);
                }

                let text_col = if !*enabled {
                    c.text_disabled
                } else if *danger && is_hovered {
                    c.danger_text
                } else {
                    c.text
                };

                let icon_col = if !*enabled {
                    c.text_disabled
                } else if *checked {
                    c.accent
                } else if *danger && is_hovered {
                    c.danger_text
                } else {
                    c.text_muted
                };

                if state.geom.has_gutter {
                    let icon_cx = pad + left_pad + 7.0 * scale;
                    let icon_cy = top + row_h * 0.5;
                    let icon_sz = 13.0 * scale;
                    if *checked {
                        draw_d2d_check_icon(rt, icon_cx, icon_cy, icon_sz, icon_col, scale);
                    } else if *icon != MenuIcon::None {
                        draw_d2d_menu_icon(rt, *icon, icon_cx, icon_cy, icon_sz, icon_col, scale);
                    }
                }

                let text_left = pad + left_pad + state.geom.gutter_px as f32;
                let text_right = if shortcut.is_empty() {
                    w - pad - 12.0 * scale
                } else {
                    w - pad - 76.0 * scale
                };

                let label_rc = D2D_RECT_F {
                    left: text_left,
                    top,
                    right: text_right.max(text_left + 40.0),
                    bottom: top + row_h,
                };
                d2d_draw_text_family(
                    rt, wf, label, label_rc, font_px, crate::ui::theme::resolve_installed_ui_font(), false, false, text_col,
                );

                if !shortcut.is_empty() {
                    let sc_rc = D2D_RECT_F {
                        left: text_right + 4.0 * scale,
                        top,
                        right: w - pad - 12.0 * scale,
                        bottom: top + row_h,
                    };
                    let sc_col = if *enabled {
                        c.text_muted
                    } else {
                        c.text_disabled
                    };
                    d2d_draw_text_family(
                        rt, wf, shortcut, sc_rc, shortcut_px, crate::ui::theme::resolve_installed_ui_font(), false, false, sc_col,
                    );
                }
            }
        }
    }
}

unsafe fn draw_d2d_check_icon(
    rt: &ID2D1DCRenderTarget,
    cx: f32,
    cy: f32,
    sz: f32,
    color: COLORREF,
    scale: f32,
) {
    let col = d2d_color_from_colorref(color);
    let Ok(br) = rt.CreateSolidColorBrush(&col, None) else {
        return;
    };
    let r = sz * 0.44;
    let sw = (1.6 * scale).max(1.2);
    let p1 = D2D_POINT_2F { x: cx - r * 0.85, y: cy + r * 0.05 };
    let p2 = D2D_POINT_2F { x: cx - r * 0.15, y: cy + r * 0.72 };
    let p3 = D2D_POINT_2F { x: cx + r * 0.95, y: cy - r * 0.65 };
    rt.DrawLine(p1, p2, &br, sw, None::<&ID2D1StrokeStyle>);
    rt.DrawLine(p2, p3, &br, sw, None::<&ID2D1StrokeStyle>);
}

unsafe fn draw_d2d_menu_icon(
    rt: &ID2D1DCRenderTarget,
    icon: MenuIcon,
    cx: f32,
    cy: f32,
    sz: f32,
    color: COLORREF,
    scale: f32,
) {
    let col = d2d_color_from_colorref(color);
    let Ok(br) = rt.CreateSolidColorBrush(&col, None) else {
        return;
    };
    let r = sz * 0.48;
    let sw = (1.25 * scale).max(1.0);
    let line = |x1: f32, y1: f32, x2: f32, y2: f32| {
        rt.DrawLine(
            D2D_POINT_2F { x: x1, y: y1 },
            D2D_POINT_2F { x: x2, y: y2 },
            &br,
            sw,
            None::<&ID2D1StrokeStyle>,
        );
    };
    let rrect = |left: f32, top: f32, right: f32, bottom: f32, rad: f32| {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            },
            radiusX: rad,
            radiusY: rad,
        };
        rt.DrawRoundedRectangle(&rr, &br, sw, None::<&ID2D1StrokeStyle>);
    };

    match icon {
        MenuIcon::None => {}
        MenuIcon::Explorer | MenuIcon::AddFolder => {
            rrect(cx - r, cy - r * 0.55, cx + r, cy + r * 0.75, 1.5 * scale);
            line(cx - r, cy - r * 0.55, cx - r * 0.75, cy - r * 0.85);
            line(cx - r * 0.75, cy - r * 0.85, cx - r * 0.1, cy - r * 0.85);
            line(cx - r * 0.1, cy - r * 0.85, cx + r * 0.1, cy - r * 0.55);
            if icon == MenuIcon::AddFolder {
                line(cx, cy - r * 0.18, cx, cy + r * 0.42);
                line(cx - r * 0.3, cy + r * 0.12, cx + r * 0.3, cy + r * 0.12);
            }
        }
        MenuIcon::Copy => {
            rrect(cx - r * 0.45, cy - r * 0.85, cx + r * 0.85, cy + r * 0.5, 1.4 * scale);
            line(cx - r * 0.85, cy - r * 0.4, cx - r * 0.85, cy + r * 0.85);
            line(cx - r * 0.85, cy + r * 0.85, cx + r * 0.45, cy + r * 0.85);
        }
        MenuIcon::Paste => {
            rrect(cx - r * 0.75, cy - r * 0.7, cx + r * 0.75, cy + r * 0.9, 1.5 * scale);
            rrect(cx - r * 0.35, cy - r * 0.95, cx + r * 0.35, cy - r * 0.45, 1.0 * scale);
        }
        MenuIcon::AddFile => {
            rrect(cx - r * 0.75, cy - r * 0.9, cx + r * 0.75, cy + r * 0.9, 1.5 * scale);
            line(cx, cy - r * 0.3, cx, cy + r * 0.35);
            line(cx - r * 0.32, cy + r * 0.02, cx + r * 0.32, cy + r * 0.02);
        }
        MenuIcon::Globe => {
            let el = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r * 0.9,
                radiusY: r * 0.9,
            };
            rt.DrawEllipse(&el, &br, sw, None::<&ID2D1StrokeStyle>);
            let inner = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r * 0.42,
                radiusY: r * 0.9,
            };
            rt.DrawEllipse(&inner, &br, sw * 0.85, None::<&ID2D1StrokeStyle>);
            line(cx - r * 0.88, cy, cx + r * 0.88, cy);
        }
        MenuIcon::Drive => {
            rrect(cx - r * 0.95, cy - r * 0.55, cx + r * 0.95, cy + r * 0.55, 2.0 * scale);
            line(cx - r * 0.55, cy + r * 0.15, cx + r * 0.15, cy + r * 0.15);
            let dot = D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: cx + r * 0.52,
                    y: cy + r * 0.15,
                },
                radiusX: 1.2 * scale,
                radiusY: 1.2 * scale,
            };
            rt.FillEllipse(&dot, &br);
        }
        MenuIcon::Remove | MenuIcon::Cancel => {
            let d = r * 0.65;
            line(cx - d, cy - d, cx + d, cy + d);
            line(cx + d, cy - d, cx - d, cy + d);
        }
        MenuIcon::Clear => {
            line(cx - r * 0.75, cy - r * 0.45, cx + r * 0.75, cy - r * 0.45);
            line(cx - r * 0.55, cy, cx + r * 0.55, cy);
            line(cx - r * 0.3, cy + r * 0.45, cx + r * 0.3, cy + r * 0.45);
        }
        MenuIcon::Trash => {
            line(cx - r * 0.85, cy - r * 0.55, cx + r * 0.85, cy - r * 0.55);
            line(cx - r * 0.3, cy - r * 0.85, cx + r * 0.3, cy - r * 0.85);
            rrect(cx - r * 0.65, cy - r * 0.55, cx + r * 0.65, cy + r * 0.85, 1.5 * scale);
            line(cx - r * 0.22, cy - r * 0.15, cx - r * 0.22, cy + r * 0.48);
            line(cx + r * 0.22, cy - r * 0.15, cx + r * 0.22, cy + r * 0.48);
        }
        MenuIcon::Refresh | MenuIcon::Reset => {
            let el = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r * 0.75,
                radiusY: r * 0.75,
            };
            rt.DrawEllipse(&el, &br, sw, None::<&ID2D1StrokeStyle>);
            line(cx + r * 0.45, cy - r * 0.78, cx + r * 0.78, cy - r * 0.25);
            line(cx + r * 0.78, cy - r * 0.25, cx + r * 0.25, cy - r * 0.28);
        }
        MenuIcon::Rename => {
            line(cx - r * 0.7, cy + r * 0.7, cx + r * 0.55, cy - r * 0.55);
            line(cx - r * 0.7, cy + r * 0.7, cx - r * 0.2, cy + r * 0.68);
            line(cx - r * 0.7, cy + r * 0.7, cx - r * 0.68, cy + r * 0.2);
            line(cx + r * 0.25, cy - r * 0.82, cx + r * 0.82, cy - r * 0.25);
        }
        MenuIcon::CheckAll => {
            rrect(cx - r * 0.8, cy - r * 0.8, cx + r * 0.8, cy + r * 0.8, 1.8 * scale);
            draw_d2d_check_icon(rt, cx, cy, sz * 0.72, color, scale);
        }
        MenuIcon::MoveLeft => {
            line(cx + r * 0.25, cy - r * 0.65, cx - r * 0.4, cy);
            line(cx - r * 0.4, cy, cx + r * 0.25, cy + r * 0.65);
        }
        MenuIcon::MoveRight => {
            line(cx - r * 0.25, cy - r * 0.65, cx + r * 0.4, cy);
            line(cx + r * 0.4, cy, cx - r * 0.25, cy + r * 0.65);
        }
        MenuIcon::Open => {
            rrect(cx - r * 0.8, cy - r * 0.5, cx + r * 0.5, cy + r * 0.8, 1.5 * scale);
            line(cx - r * 0.1, cy + r * 0.1, cx + r * 0.8, cy - r * 0.8);
            line(cx + r * 0.25, cy - r * 0.8, cx + r * 0.8, cy - r * 0.8);
            line(cx + r * 0.8, cy - r * 0.8, cx + r * 0.8, cy - r * 0.25);
        }
        MenuIcon::Pause => {
            line(cx - r * 0.35, cy - r * 0.65, cx - r * 0.35, cy + r * 0.65);
            line(cx + r * 0.35, cy - r * 0.65, cx + r * 0.35, cy + r * 0.65);
        }
        MenuIcon::Play => {
            line(cx - r * 0.45, cy - r * 0.68, cx + r * 0.65, cy);
            line(cx + r * 0.65, cy, cx - r * 0.45, cy + r * 0.68);
            line(cx - r * 0.45, cy + r * 0.68, cx - r * 0.45, cy - r * 0.68);
        }
        MenuIcon::Settings => {
            let outer = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r * 0.72,
                radiusY: r * 0.72,
            };
            let inner = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r * 0.3,
                radiusY: r * 0.3,
            };
            rt.DrawEllipse(&outer, &br, sw, None::<&ID2D1StrokeStyle>);
            rt.DrawEllipse(&inner, &br, sw, None::<&ID2D1StrokeStyle>);
        }
        MenuIcon::Update => {
            line(cx, cy - r * 0.75, cx, cy + r * 0.35);
            line(cx - r * 0.4, cy - r * 0.05, cx, cy + r * 0.35);
            line(cx + r * 0.4, cy - r * 0.05, cx, cy + r * 0.35);
            line(cx - r * 0.7, cy + r * 0.72, cx + r * 0.7, cy + r * 0.72);
        }
        MenuIcon::Exit => {
            line(cx - r * 0.8, cy - r * 0.75, cx - r * 0.8, cy + r * 0.75);
            line(cx - r * 0.8, cy - r * 0.75, cx + r * 0.05, cy - r * 0.75);
            line(cx - r * 0.8, cy + r * 0.75, cx + r * 0.05, cy + r * 0.75);
            line(cx - r * 0.25, cy, cx + r * 0.8, cy);
            line(cx + r * 0.4, cy - r * 0.38, cx + r * 0.8, cy);
            line(cx + r * 0.4, cy + r * 0.38, cx + r * 0.8, cy);
        }
    }
}

unsafe fn paint_fluent_menu_gdi(hdc: HDC, rc: &RECT, state: &MenuPopupState) {
    let c = menu_colors(state.is_dark);
    let scale = state.dpi.max(96) as f32 / 96.0;
    let bg_br = CreateSolidBrush(c.bg);
    FillRect(hdc, rc, bg_br);
    let _ = DeleteObject(HGDIOBJ(bg_br.0));

    let face = to_wide(crate::ui::theme::resolve_installed_ui_font());
    let font = CreateFontW(
        -((13.5 * scale).round() as i32),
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
    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
    SetBkMode(hdc, TRANSPARENT);

    let pad = state.geom.pad_px;
    let left_pad = if state.geom.has_gutter {
        (10.0 * scale).round() as i32
    } else {
        (14.0 * scale).round() as i32
    };

    for (idx, entry) in state.entries.iter().enumerate() {
        let top = state.geom.row_tops_px[idx];
        let row_h = state.geom.row_heights_px[idx];
        match entry {
            MenuEntry::Separator => {
                let pen = CreatePen(PS_SOLID, 1, c.separator);
                let op = SelectObject(hdc, HGDIOBJ(pen.0));
                let sy = top + row_h / 2;
                let _ = windows::Win32::Graphics::Gdi::MoveToEx(hdc, pad + 8, sy, None);
                let _ = windows::Win32::Graphics::Gdi::LineTo(hdc, rc.right - pad - 8, sy);
                let _ = SelectObject(hdc, op);
                let _ = DeleteObject(HGDIOBJ(pen.0));
            }
            MenuEntry::Item {
                label,
                shortcut,
                enabled,
                danger,
                ..
            } => {
                let is_hovered = *enabled && state.hovered == Some(idx);
                if is_hovered {
                    let hbr = CreateSolidBrush(if *danger { c.danger_hover } else { c.hover });
                    let hpen = CreatePen(PS_SOLID, 1, if *danger { c.danger_hover } else { c.hover });
                    let op = SelectObject(hdc, HGDIOBJ(hpen.0));
                    let ob = SelectObject(hdc, HGDIOBJ(hbr.0));
                    let rad = (4.0 * scale).round() as i32;
                    let _ = RoundRect(hdc, pad, top + 1, rc.right - pad, top + row_h - 1, rad, rad);
                    let _ = SelectObject(hdc, op);
                    let _ = SelectObject(hdc, ob);
                    let _ = DeleteObject(HGDIOBJ(hbr.0));
                    let _ = DeleteObject(HGDIOBJ(hpen.0));
                }
                SetTextColor(
                    hdc,
                    if !*enabled {
                        c.text_disabled
                    } else if *danger && is_hovered {
                        c.danger_text
                    } else {
                        c.text
                    },
                );
                let mut tr = RECT {
                    left: pad + left_pad + state.geom.gutter_px,
                    top,
                    right: rc.right - pad - 12,
                    bottom: top + row_h,
                };
                let mut w: Vec<u16> = label.encode_utf16().collect();
                let _ = DrawTextW(hdc, &mut w, &mut tr, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                if !shortcut.is_empty() {
                    SetTextColor(hdc, if *enabled { c.text_muted } else { c.text_disabled });
                    let mut sw: Vec<u16> = shortcut.encode_utf16().collect();
                    let _ = DrawTextW(hdc, &mut sw, &mut tr, DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                }
            }
        }
    }

    let _ = SelectObject(hdc, old_font);
    let _ = DeleteObject(HGDIOBJ(font.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_geometry_scales_with_dpi_and_collapses_unused_icon_gutter() {
        let with_icons = FluentMenu::new()
            .item(1, "Reveal in Explorer")
            .icon(MenuIcon::Explorer)
            .separator()
            .item(2, "Remove")
            .icon(MenuIcon::Remove)
            .danger(true);
        let g100 = compute_menu_geometry(&with_icons.entries, 120, 0, true, false, 96);
        let g150 = compute_menu_geometry(&with_icons.entries, 180, 0, true, false, 144);
        assert!(g100.gutter_px > 0);
        assert!(g150.width_px > g100.width_px);
        assert!(g150.height_px > g100.height_px);
        assert_eq!(g100.row_tops_px.len(), 3);

        let no_icons = FluentMenu::new().item(1, "Option A").item(2, "Option B");
        let g_no_gutter = compute_menu_geometry(&no_icons.entries, 100, 0, false, false, 96);
        assert_eq!(g_no_gutter.gutter_px, 0);
    }

    #[test]
    fn menu_position_flips_inside_monitor_work_area_at_edges() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        // Normal interior click stays anchored right/down
        let (x, y, flipped) = compute_menu_position(POINT { x: 400, y: 300 }, 240, 220, work, 6);
        assert_eq!((x, y, flipped), (400, 300, false));

        // Near bottom-right corner flips cleanly inside work area
        let (x2, y2, flipped2) = compute_menu_position(POINT { x: 1890, y: 1010 }, 240, 220, work, 6);
        assert!(flipped2);
        assert!(x2 >= work.left + 6 && x2 + 240 <= work.right - 6);
        assert!(y2 >= work.top + 6 && y2 + 220 <= work.bottom - 6);
    }

    #[test]
    fn keyboard_navigation_skips_separators_and_disabled_items() {
        let menu = FluentMenu::new()
            .item(1, "First")
            .item(2, "Disabled")
            .enabled(false)
            .separator()
            .item(3, "Last");

        assert_eq!(next_enabled_index(&menu.entries, None, 1), Some(0));
        assert_eq!(next_enabled_index(&menu.entries, Some(0), 1), Some(3));
        assert_eq!(next_enabled_index(&menu.entries, Some(3), 1), Some(0));
        assert_eq!(next_enabled_index(&menu.entries, Some(0), -1), Some(3));
        assert_eq!(first_enabled_index(&menu.entries), Some(0));
        assert_eq!(last_enabled_index(&menu.entries), Some(3));

        let all_disabled = FluentMenu::new()
            .item(1, "Off")
            .enabled(false)
            .separator();
        assert_eq!(next_enabled_index(&all_disabled.entries, None, 1), None);
    }

    #[test]
    fn win32_menu_label_strips_mnemonics_and_splits_shortcuts() {
        assert_eq!(
            parse_win32_menu_label("E&xit\tAlt+F4"),
            ("Exit".to_owned(), "Alt+F4".to_owned())
        );
        assert_eq!(
            parse_win32_menu_label("結束(&X)\tAlt+F4"),
            ("結束".to_owned(), "Alt+F4".to_owned())
        );
        assert_eq!(
            parse_win32_menu_label("Copy && Paste"),
            ("Copy & Paste".to_owned(), String::new())
        );
    }
}
