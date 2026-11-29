use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, SelectObject, SetBkMode,
    SetTextColor, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, HBRUSH, HFONT, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetWindowLongPtrW, LoadCursorW,
    MoveWindow, RegisterClassExW, SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY,
    LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_RESETCONTENT, LB_SETITEMHEIGHT, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOW, WM_CTLCOLORLISTBOX, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_SIZE,
    WNDCLASSEXW, WS_CHILD, WS_EX_WINDOWEDGE, WS_HSCROLL, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::ui::{
    enable_dark_titlebar, to_wide, COL_BG, COL_CYAN, COL_GREEN, COL_RED, COL_SURFACE, COL_TEXT,
    COL_TEXT_DIM,
};

const COL_DIFF_ADD_BG: u32 = 0x00263A1E; // #1E3A26 (BGR)
const COL_DIFF_DEL_BG: u32 = 0x00201E3D; // #3D1E20 (BGR)
const COL_DIFF_HUNK_BG: u32 = 0x00362B1F; // #1F2B36 (BGR)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Header,
    Hunk,
    Added,
    Removed,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub kind: DiffLineKind,
    pub text: String,
}

/// Parses unified `git diff` text into structured lines with old/new line numbers.
pub fn parse_diff(raw: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let mut old_ln: u32 = 0;
    let mut new_ln: u32 = 0;

    for line in raw.lines() {
        if line.starts_with("@@") {
            if let Some((o, n)) = parse_hunk_header(line) {
                old_ln = o;
                new_ln = n;
            }
            out.push(DiffLine {
                old_line: None,
                new_line: None,
                kind: DiffLineKind::Hunk,
                text: line.to_owned(),
            });
        } else if line.starts_with("diff --git")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
        {
            out.push(DiffLine {
                old_line: None,
                new_line: None,
                kind: DiffLineKind::Header,
                text: line.to_owned(),
            });
        } else if line.starts_with('+') {
            let cur = if new_ln > 0 { Some(new_ln) } else { None };
            if new_ln > 0 {
                new_ln += 1;
            }
            out.push(DiffLine {
                old_line: None,
                new_line: cur,
                kind: DiffLineKind::Added,
                text: line.to_owned(),
            });
        } else if line.starts_with('-') {
            let cur = if old_ln > 0 { Some(old_ln) } else { None };
            if old_ln > 0 {
                old_ln += 1;
            }
            out.push(DiffLine {
                old_line: cur,
                new_line: None,
                kind: DiffLineKind::Removed,
                text: line.to_owned(),
            });
        } else {
            let o = if old_ln > 0 { Some(old_ln) } else { None };
            let n = if new_ln > 0 { Some(new_ln) } else { None };
            if old_ln > 0 {
                old_ln += 1;
            }
            if new_ln > 0 {
                new_ln += 1;
            }
            out.push(DiffLine {
                old_line: o,
                new_line: n,
                kind: DiffLineKind::Context,
                text: line.to_owned(),
            });
        }
    }
    out
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    // Example: @@ -12,7 +15,9 @@ fn foo()
    let rest = line.strip_prefix("@@ ")?;
    let mut parts = rest.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let old_start = old_part.split(',').next()?.parse::<u32>().ok()?;
    let new_start = new_part.split(',').next()?.parse::<u32>().ok()?;
    Some((old_start, new_start))
}

pub unsafe fn draw_diff_line(dis: &DRAWITEMSTRUCT, line: &DiffLine, font_mono: HFONT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;

    let (bg, fg) = match line.kind {
        DiffLineKind::Added => (COL_DIFF_ADD_BG, COL_GREEN),
        DiffLineKind::Removed => (COL_DIFF_DEL_BG, COL_RED),
        DiffLineKind::Hunk => (COL_DIFF_HUNK_BG, COL_CYAN),
        DiffLineKind::Header => (COL_BG, COL_TEXT_DIM),
        DiffLineKind::Context => (COL_SURFACE, COL_TEXT),
    };

    let br = CreateSolidBrush(COLORREF(bg));
    FillRect(hdc, &rc, br);
    let _ = DeleteObject(br);

    let old_font = SelectObject(hdc, font_mono);
    SetBkMode(hdc, TRANSPARENT);

    let gutter_w = 82;
    let old_s = line.old_line.map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".to_owned());
    let new_s = line.new_line.map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".to_owned());
    let gutter = format!("{old_s} {new_s} |");

    SetTextColor(hdc, COLORREF(COL_TEXT_DIM));
    let mut gw: Vec<u16> = gutter.encode_utf16().collect();
    let mut grc = RECT {
        left: rc.left + 4,
        top: rc.top,
        right: rc.left + gutter_w,
        bottom: rc.bottom,
    };
    DrawTextW(hdc, &mut gw, &mut grc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

    SetTextColor(hdc, COLORREF(fg));
    let expanded = line.text.replace('\t', "    ");
    let mut tw: Vec<u16> = expanded.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + gutter_w + 6,
        top: rc.top,
        right: rc.right - 4,
        bottom: rc.bottom,
    };
    DrawTextW(hdc, &mut tw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(hdc, old_font);
}

struct PopoutDiffState {
    listbox: HWND,
    lines: Vec<DiffLine>,
    font_mono: HFONT,
    br_surface: HBRUSH,
}

static REGISTER_POPOUT: Once = Once::new();

/// Opens a dedicated, resizable, Per-Monitor DPI Fluent Diff Viewer popup window.
pub fn open_popout_diff_window(owner: HWND, title: &str, lines: Vec<DiffLine>) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        REGISTER_POPOUT.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(popout_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: CreateSolidBrush(COLORREF(COL_BG)),
                lpszClassName: w!("GitPushGuiPopoutDiff"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });

        let dpi = GetDpiForWindow(owner).max(96);
        let scale = |dip: i32| ((dip as f32) * (dpi as f32) / 96.0).round() as i32;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: scale(960),
            bottom: scale(680),
        };
        let _ = AdjustWindowRectExForDpi(&mut wr, WS_OVERLAPPEDWINDOW, false, WS_EX_WINDOWEDGE, dpi);

        let title_w = to_wide(&format!("Diff Viewer — {title}"));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_WINDOWEDGE,
            w!("GitPushGuiPopoutDiff"),
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            120,
            90,
            wr.right - wr.left,
            wr.bottom - wr.top,
            owner,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        enable_dark_titlebar(hwnd);

        let mut cr = RECT::default();
        let _ = GetClientRect(hwnd, &mut cr);
        let Ok(listbox) = CreateWindowExW(
            Default::default(),
            w!("LISTBOX"),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WS_HSCROLL
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    (LBS_OWNERDRAWFIXED | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32,
                ),
            0,
            0,
            cr.right,
            cr.bottom,
            hwnd,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let font_mono = CreateFontW(
            -scale(13),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            DEFAULT_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Cascadia Mono"),
        );
        let br_surface = CreateSolidBrush(COLORREF(COL_SURFACE));
        SendMessageW(listbox, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(scale(20) as isize));
        SendMessageW(listbox, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let empty = to_wide("");
        for _ in &lines {
            SendMessageW(listbox, LB_ADDSTRING, WPARAM(0), LPARAM(empty.as_ptr() as isize));
        }

        let state = Box::new(PopoutDiffState {
            listbox,
            lines,
            font_mono,
            br_surface,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
}

unsafe extern "system" fn popout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopoutDiffState;
    match msg {
        WM_SIZE => {
            if !ptr.is_null() {
                let st = &*ptr;
                let w = (lparam.0 & 0xFFFF) as i32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as i32;
                let _ = MoveWindow(st.listbox, 0, 0, w, h, true);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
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
            LRESULT(0)
        }
        WM_CTLCOLORLISTBOX => {
            if !ptr.is_null() {
                return LRESULT((*ptr).br_surface.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            if !ptr.is_null() {
                let st = &*ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                let idx = dis.itemID as usize;
                if idx < st.lines.len() {
                    draw_diff_line(dis, &st.lines[idx], st.font_mono);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let st = Box::from_raw(ptr);
                let _ = DeleteObject(st.font_mono);
                let _ = DeleteObject(st.br_surface);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unified_diff_with_line_numbers() {
        let raw = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,4 @@ fn demo() {
 let a = 1;
-let b = 2;
+let b = 3;
+let c = 4;
";
        let lines = parse_diff(raw);
        assert_eq!(lines[3].kind, DiffLineKind::Hunk);
        assert_eq!(lines[4].old_line, Some(10));
        assert_eq!(lines[4].new_line, Some(10));
        assert_eq!(lines[5].kind, DiffLineKind::Removed);
        assert_eq!(lines[5].old_line, Some(11));
        assert_eq!(lines[5].new_line, None);
        assert_eq!(lines[6].kind, DiffLineKind::Added);
        assert_eq!(lines[6].old_line, None);
        assert_eq!(lines[6].new_line, Some(11));
        assert_eq!(lines[7].new_line, Some(12));
    }
}
