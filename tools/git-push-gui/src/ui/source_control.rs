use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, RoundRect, SelectObject,
    SetBkMode, SetTextColor, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, HFONT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, TrackPopupMenu, MF_SEPARATOR,
    MF_STRING, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
};

use crate::git::status::{FileEntry, FileStatus};
use crate::i18n::I18n;
use crate::ui::{
    to_wide, COL_ACCENT, COL_BG, COL_BLUE, COL_BORDER, COL_GREEN, COL_RED, COL_SURFACE,
    COL_SURFACE_ALT, COL_SURFACE_SEL, COL_TEXT, COL_TEXT_DIM, COL_YELLOW,
};

#[derive(Debug, Clone)]
pub enum SourceRow {
    Header {
        staged: bool,
        count: usize,
        expanded: bool,
    },
    File(FileEntry),
    CleanPlaceholder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowClickAction {
    ToggleHeader(bool),
    SelectDiff(FileEntry),
    Stage(String),
    Unstage(String),
    Discard(FileEntry),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    Stage,
    Unstage,
    Discard,
    IgnorePath,
    IgnoreExt,
    OpenFile,
    RevealInExplorer,
}

pub fn build_source_rows(
    staged: &[FileEntry],
    unstaged: &[FileEntry],
    staged_expanded: bool,
    unstaged_expanded: bool,
) -> Vec<SourceRow> {
    if staged.is_empty() && unstaged.is_empty() {
        return vec![SourceRow::CleanPlaceholder];
    }
    let mut rows = Vec::new();
    if !staged.is_empty() {
        rows.push(SourceRow::Header {
            staged: true,
            count: staged.len(),
            expanded: staged_expanded,
        });
        if staged_expanded {
            for f in staged {
                rows.push(SourceRow::File(f.clone()));
            }
        }
    }
    if !unstaged.is_empty() {
        rows.push(SourceRow::Header {
            staged: false,
            count: unstaged.len(),
            expanded: unstaged_expanded,
        });
        if unstaged_expanded {
            for f in unstaged {
                rows.push(SourceRow::File(f.clone()));
            }
        }
    }
    rows
}

fn badge_color(st: FileStatus) -> u32 {
    match st {
        FileStatus::Modified => COL_YELLOW,
        FileStatus::Added | FileStatus::Untracked => COL_GREEN,
        FileStatus::Deleted | FileStatus::Conflicted => COL_RED,
        FileStatus::Renamed => COL_BLUE,
    }
}

/// Computes the micro-button rects (btn1 = Stage/Unstage, btn2 = Discard for unstaged) inside a row.
pub fn row_micro_rects(row_rect: RECT, staged: bool) -> (RECT, Option<RECT>) {
    let h = row_rect.bottom - row_rect.top;
    let bw = 24;
    let bh = (h - 6).max(16);
    let top = row_rect.top + (h - bh) / 2;
    let right_margin = 6;
    if staged {
        let btn1 = RECT {
            left: row_rect.right - right_margin - bw,
            top,
            right: row_rect.right - right_margin,
            bottom: top + bh,
        };
        (btn1, None)
    } else {
        let btn_discard = RECT {
            left: row_rect.right - right_margin - bw,
            top,
            right: row_rect.right - right_margin,
            bottom: top + bh,
        };
        let btn_stage = RECT {
            left: btn_discard.left - 4 - bw,
            top,
            right: btn_discard.left - 4,
            bottom: top + bh,
        };
        (btn_stage, Some(btn_discard))
    }
}

pub fn hit_test_row_click(row: &SourceRow, row_rect: RECT, click_x: i32) -> RowClickAction {
    match row {
        SourceRow::CleanPlaceholder => RowClickAction::None,
        SourceRow::Header { staged, .. } => RowClickAction::ToggleHeader(*staged),
        SourceRow::File(entry) => {
            let (btn1, btn2) = row_micro_rects(row_rect, entry.staged);
            if click_x >= btn1.left && click_x <= btn1.right {
                if entry.staged {
                    return RowClickAction::Unstage(entry.path.clone());
                } else {
                    return RowClickAction::Stage(entry.path.clone());
                }
            }
            if let Some(b2) = btn2 {
                if click_x >= b2.left && click_x <= b2.right {
                    return RowClickAction::Discard(entry.clone());
                }
            }
            RowClickAction::SelectDiff(entry.clone())
        }
    }
}

unsafe fn draw_micro_btn(hdc: windows::Win32::Graphics::Gdi::HDC, rc: RECT, label: &str, col: u32) {
    let br = CreateSolidBrush(COLORREF(COL_SURFACE_ALT));
    let pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 5, 5);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);

    SetTextColor(hdc, COLORREF(col));
    let mut w: Vec<u16> = label.encode_utf16().collect();
    let mut tr = rc;
    DrawTextW(hdc, &mut w, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

pub unsafe fn draw_source_row(
    dis: &DRAWITEMSTRUCT,
    row: &SourceRow,
    i18n: &I18n,
    font: HFONT,
    font_bold: HFONT,
) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;

    SetBkMode(hdc, TRANSPARENT);
    match row {
        SourceRow::CleanPlaceholder => {
            let br = CreateSolidBrush(COLORREF(COL_SURFACE));
            FillRect(hdc, &rc, br);
            let _ = DeleteObject(br);
            let old = SelectObject(hdc, font);
            SetTextColor(hdc, COLORREF(COL_TEXT_DIM));
            let mut w: Vec<u16> = i18n.t("sc.clean").encode_utf16().collect();
            let mut tr = RECT {
                left: rc.left + 10,
                top: rc.top,
                right: rc.right - 8,
                bottom: rc.bottom,
            };
            DrawTextW(hdc, &mut w, &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, old);
        }
        SourceRow::Header {
            staged,
            count,
            expanded,
        } => {
            let br = CreateSolidBrush(COLORREF(COL_BG));
            FillRect(hdc, &rc, br);
            let _ = DeleteObject(br);
            let arrow = if *expanded { "v" } else { ">" };
            let key = if *staged {
                "sc.staged_hdr"
            } else {
                "sc.changes_hdr"
            };
            let cnt = count.to_string();
            let title = format!("{arrow}  {}", i18n.tf(key, &[("count", &cnt)]));
            let old = SelectObject(hdc, font_bold);
            SetTextColor(hdc, COLORREF(if *staged { COL_GREEN } else { COL_ACCENT }));
            let mut w: Vec<u16> = title.encode_utf16().collect();
            let mut tr = RECT {
                left: rc.left + 8,
                top: rc.top,
                right: rc.right - 8,
                bottom: rc.bottom,
            };
            DrawTextW(
                hdc,
                &mut w,
                &mut tr,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old);
        }
        SourceRow::File(entry) => {
            let bg = if selected {
                COL_SURFACE_SEL
            } else {
                COL_SURFACE
            };
            let br = CreateSolidBrush(COLORREF(bg));
            FillRect(hdc, &rc, br);
            let _ = DeleteObject(br);

            // Colored status badge
            let bcol = badge_color(entry.status);
            let old_b = SelectObject(hdc, font_bold);
            SetTextColor(hdc, COLORREF(bcol));
            let mut bw: Vec<u16> = entry.status.badge().encode_utf16().collect();
            let mut brc = RECT {
                left: rc.left + 10,
                top: rc.top,
                right: rc.left + 28,
                bottom: rc.bottom,
            };
            DrawTextW(hdc, &mut bw, &mut brc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, old_b);

            // Micro-action buttons on right
            let (btn1, btn2) = row_micro_rects(rc, entry.staged);
            let old_f = SelectObject(hdc, font);
            if entry.staged {
                draw_micro_btn(hdc, btn1, "-", COL_YELLOW);
            } else {
                draw_micro_btn(hdc, btn1, "+", COL_GREEN);
                if let Some(b2) = btn2 {
                    draw_micro_btn(hdc, b2, "x", COL_RED);
                }
            }

            // File path label
            let text_right = btn1.left - 8;
            SetTextColor(hdc, COLORREF(COL_TEXT));
            let display = match &entry.orig_path {
                Some(orig) => format!("{}  <-  {}", entry.path, orig),
                None => entry.path.clone(),
            };
            let mut pw: Vec<u16> = display.encode_utf16().collect();
            let mut prc = RECT {
                left: rc.left + 32,
                top: rc.top,
                right: text_right.max(rc.left + 40),
                bottom: rc.bottom,
            };
            DrawTextW(
                hdc,
                &mut pw,
                &mut prc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(hdc, old_f);
        }
    }
}

pub fn show_context_menu(hwnd: HWND, entry: &FileEntry, i18n: &I18n) -> Option<ContextMenuAction> {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return None;
        };
        let add_item = |id: usize, text: &str| {
            let w = to_wide(text);
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR::from_raw(w.as_ptr()));
        };

        if entry.staged {
            add_item(2, i18n.t("ctx.unstage"));
        } else {
            add_item(1, i18n.t("ctx.stage"));
            add_item(3, i18n.t("ctx.discard"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(4, i18n.t("ctx.ignore_path"));
        let ext = std::path::Path::new(&entry.path)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty());
        if let Some(e) = ext {
            let lbl = i18n.tf("ctx.ignore_ext", &[("ext", e)]);
            add_item(5, &lbl);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(6, i18n.t("ctx.open_file"));
        add_item(7, i18n.t("ctx.reveal"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);

        match cmd {
            1 => Some(ContextMenuAction::Stage),
            2 => Some(ContextMenuAction::Unstage),
            3 => Some(ContextMenuAction::Discard),
            4 => Some(ContextMenuAction::IgnorePath),
            5 => Some(ContextMenuAction::IgnoreExt),
            6 => Some(ContextMenuAction::OpenFile),
            7 => Some(ContextMenuAction::RevealInExplorer),
            _ => None,
        }
    }
}
