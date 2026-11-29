pub mod diff_viewer;
pub mod source_control;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HANDLE, HGLOBAL, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, RoundRect, SelectObject, SetBkMode,
    SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HFONT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW, SetWindowTextW};

pub const COL_BG: u32 = 0x001B1B1B;
pub const COL_SURFACE: u32 = 0x00262626;
pub const COL_SURFACE_ALT: u32 = 0x002D2D2D;
pub const COL_SURFACE_SEL: u32 = 0x003B3B3B;
pub const COL_BORDER: u32 = 0x00444444;
pub const COL_TEXT: u32 = 0x00F3F3F3;
pub const COL_TEXT_DIM: u32 = 0x00AAAAAA;
pub const COL_ACCENT: u32 = 0x00D47800; // #0078D4 (BGR)
pub const COL_ACCENT_DARK: u32 = 0x009E5A00;
pub const COL_ORANGE: u32 = 0x001E69D2; // #D2691E / Warning orange (BGR)
pub const COL_GREEN: u32 = 0x0057C14E; // #4EC157 (BGR)
pub const COL_YELLOW: u32 = 0x004CC3F2; // #F2C34C (BGR)
pub const COL_RED: u32 = 0x005C5CE6; // #E65C5C (BGR)
pub const COL_BLUE: u32 = 0x00F0A44D; // #4DA4F0 (BGR)
pub const COL_CYAN: u32 = 0x00D6B64B; // #4BB6D6 (BGR)

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

pub fn set_text(hwnd: HWND, text: &str) {
    let w = to_wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(w.as_ptr()));
    }
}

pub fn enable_dark_titlebar(hwnd: HWND) {
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
    }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let wide = to_wide(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                let ptr = GlobalLock(hmem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    // CF_UNICODETEXT = 13
                    let _ = SetClipboardData(13, HANDLE(hmem.0));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnStyle {
    Standard,
    Accent,
    WarningOrange,
    Danger,
    ActiveTab,
    InactiveTab,
}

pub unsafe fn draw_fluent_owner_button(dis: &DRAWITEMSTRUCT, style: BtnStyle, font: HFONT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;

    let (fill, border, text_col) = match style {
        BtnStyle::Accent => {
            if disabled {
                (COL_SURFACE, COL_BORDER, COL_TEXT_DIM)
            } else if pressed {
                (COL_ACCENT_DARK, COL_ACCENT, COL_TEXT)
            } else {
                (COL_ACCENT, COL_ACCENT, COL_TEXT)
            }
        }
        BtnStyle::WarningOrange => {
            if disabled {
                (COL_SURFACE, COL_BORDER, COL_TEXT_DIM)
            } else if pressed {
                (0x00144C99, COL_ORANGE, COL_TEXT)
            } else {
                (COL_ORANGE, COL_ORANGE, COL_TEXT)
            }
        }
        BtnStyle::Danger => {
            if disabled {
                (COL_SURFACE, COL_BORDER, COL_TEXT_DIM)
            } else if pressed {
                (0x00333399, COL_RED, COL_TEXT)
            } else {
                (0x0038388A, COL_RED, COL_TEXT)
            }
        }
        BtnStyle::ActiveTab => (COL_ACCENT, COL_ACCENT, COL_TEXT),
        BtnStyle::InactiveTab => {
            if pressed {
                (COL_SURFACE_SEL, COL_BORDER, COL_TEXT)
            } else {
                (COL_SURFACE, COL_BORDER, COL_TEXT_DIM)
            }
        }
        BtnStyle::Standard => {
            if disabled {
                (COL_BG, COL_BORDER, COL_TEXT_DIM)
            } else if pressed {
                (COL_SURFACE_SEL, COL_ACCENT, COL_TEXT)
            } else {
                (COL_SURFACE_ALT, COL_BORDER, COL_TEXT)
            }
        }
    };

    let bg_br = CreateSolidBrush(COLORREF(COL_BG));
    windows::Win32::Graphics::Gdi::FillRect(hdc, &rc, bg_br);
    let _ = DeleteObject(bg_br);

    let br = CreateSolidBrush(COLORREF(fill));
    let pen = CreatePen(PS_SOLID, 1, COLORREF(border));
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, 8);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);

    let txt = get_text(dis.hwndItem);
    let mut wide: Vec<u16> = txt.encode_utf16().collect();
    let old_font = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, COLORREF(text_col));
    let mut trc = RECT {
        left: rc.left + 4,
        top: rc.top,
        right: rc.right - 4,
        bottom: rc.bottom,
    };
    DrawTextW(
        hdc,
        &mut wide,
        &mut trc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(hdc, old_font);
}

#[allow(dead_code)]
fn _keep_hglobal_import(_: HGLOBAL) {}
