//! Fluent "What's New" (scrollable changelog), Keyboard Shortcuts (2-column Fluent keycaps),
//! and LAN Web Phone Remote (scannable QR code + PIN + URL) dialogs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
    InvalidateRect, LineTo, MoveToEx, RoundRect, ScreenToClient, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HDC, HGDIOBJ, PAINTSTRUCT, PS_SOLID,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;
use crate::platform::settings::Settings;
use crate::ui::fluent_dialog::{
    apply_dark_scrollbar_theme, run_fluent_modal, run_fluent_modal_ex, FluentThemeResources,
};
use crate::ui::i18n::{fill_template, t, tf};
use crate::ui::theme::{draw_fluent_button, ColorToken};

const ID_BTN_CLOSE: i32 = 5201;
const ID_BTN_COPY_URL: i32 = 5202;
const ID_BTN_STOP_REMOTE: i32 = 5203;
const ID_BODY_EDIT: i32 = 5204;

fn to_color_ref(c: crate::ui::theme::Color) -> COLORREF {
    COLORREF(
        (((c.rgb >> 16) & 0xFF) as u32)
            | (((c.rgb >> 8) & 0xFF) as u32) << 8
            | ((c.rgb & 0xFF) as u32) << 16,
    )
}

unsafe fn draw_text_line(
    hdc: HDC,
    text: &str,
    rc: &mut RECT,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    // Guard both empty strings and empty rectangles: an empty Rust `Vec<u16>` has a dangling
    // pointer (0x2 for UTF-16), and `DrawTextW` dereferences it for zero-length text — that was
    // the USER32 access violation (read at 0x2) when a received file had no size (missing path).
    if hdc.is_invalid() || text.is_empty() || rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    let mut w: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut w, rc, flags);
}

const EMBEDDED_CHANGELOG: &str = include_str!("../../CHANGELOG.md");

/// Formats the embedded `CHANGELOG.md` into clean CRLF plain text for the Fluent scrollable view.
fn format_changelog_for_display(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 128);
    for line in raw.lines() {
        let trimmed = line.trim_end();
        if trimmed.starts_with("# ") {
            continue;
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            if !out.is_empty() {
                out.push_str("\r\n");
            }
            out.push_str("━━ ");
            out.push_str(rest.trim());
            out.push_str(" ━━\r\n");
        } else if let Some(rest) = trimmed.strip_prefix("### ") {
            out.push_str("\r\n[");
            out.push_str(rest.trim());
            out.push_str("]\r\n");
        } else if let Some(rest) = trimmed.strip_prefix("- ") {
            out.push_str("  • ");
            out.push_str(rest);
            out.push_str("\r\n");
        } else if let Some(rest) = trimmed.strip_prefix("  - ") {
            out.push_str("      ◦ ");
            out.push_str(rest);
            out.push_str("\r\n");
        } else if !trimmed.is_empty() {
            out.push_str(trimmed);
            out.push_str("\r\n");
        }
    }
    out.trim().to_string()
}

/// Displays the Fluent scrollable "What's New" dialog after upgrading to a new SuperCopy version.
pub fn show_whats_new_dialog(parent: HWND, is_dark: bool, dpi: u32) {
    let version = env!("SUPERCOPY_VERSION");
    let title = fill_template(tf("whats_new.title"), &[version]);
    let heading = fill_template(tf("whats_new.heading"), &[version]);
    let body = format_changelog_for_display(EMBEDDED_CHANGELOG);
    let close_label = t("whats_new.close").to_string();

    let width_dip = 620;
    let height_dip = 520;

    run_fluent_modal(
        parent,
        &title,
        width_dip,
        height_dip,
        is_dark,
        dpi,
        |hwnd, theme| unsafe {
            let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let cls_edit = to_wide("EDIT");
            let cls_btn = to_wide("BUTTON");
            let body_w = to_wide(&body);
            let close_w = to_wide(&close_label);

            // Scrollable read-only multiline EDIT with dark Fluent scrollbar.
            if let Ok(ed) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_edit.as_ptr()),
                PCWSTR::from_raw(body_w.as_ptr()),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_VSCROLL.0
                        | WS_TABSTOP.0
                        | (ES_MULTILINE as u32)
                        | (ES_READONLY as u32)
                        | (ES_AUTOVSCROLL as u32),
                ),
                theme.px(28),
                theme.px(60),
                theme.px(width_dip - 56),
                theme.px(height_dip - 134),
                Some(&hwnd),
                Some(&HMENU(ID_BODY_EDIT as usize as *mut _)),
                inst,
                None,
            ) {
                apply_dark_scrollbar_theme(ed, theme.is_dark);
                let _ = SendMessageW(ed, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
            }

            let btn_w = 116;
            let btn_h = 34;
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(close_w.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32)),
                theme.px(width_dip - 20 - btn_w),
                theme.px(height_dip - 50),
                theme.px(btn_w),
                theme.px(btn_h),
                Some(&hwnd),
                Some(&HMENU(ID_BTN_CLOSE as usize as *mut _)),
                inst,
                None,
            );
        },
        |hwnd, msg, wparam, lparam, theme: &FluentThemeResources| unsafe {
            let paint_card = |hdc: HDC| {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(hdc, &rc, theme.canvas_brush);

                let pal = if theme.is_dark {
                    crate::ui::theme::make_dark_palette()
                } else {
                    crate::ui::theme::make_light_palette()
                };
                let border_col = to_color_ref(pal.colors[ColorToken::BorderSubtle as usize]);
                let pen = CreatePen(PS_SOLID, 1, border_col);
                let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                let old_br = SelectObject(hdc, HGDIOBJ(theme.surface_brush.0));
                let rad = theme.px(8);
                let _ = RoundRect(
                    hdc,
                    theme.px(16),
                    theme.px(14),
                    theme.px(width_dip - 16),
                    theme.px(height_dip - 62),
                    rad,
                    rad,
                );
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_br);
                let _ = DeleteObject(HGDIOBJ(pen.0));

                // Draw heading directly on the card (zero mismatched STATIC box!).
                let old_font = SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, theme.text_color);
                let mut hdr_rc = RECT {
                    left: theme.px(28),
                    top: theme.px(22),
                    right: theme.px(width_dip - 28),
                    bottom: theme.px(52),
                };
                draw_text_line(hdc, &heading, &mut hdr_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                SelectObject(hdc, old_font);
            };
            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    paint_card(hdc);
                    let _ = EndPaint(hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_PRINTCLIENT => {
                    paint_card(HDC(wparam.0 as *mut _));
                    Some(LRESULT(0))
                }
                WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                    let hdc = HDC(wparam.0 as *mut _);
                    SetBkColor(hdc, theme.surface_color);
                    SetTextColor(hdc, theme.text_color);
                    Some(LRESULT(theme.surface_brush.0 as isize))
                }
                WM_DRAWITEM => {
                    if lparam.0 == 0 {
                        return None;
                    }
                    let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    if dis.CtlID as i32 == ID_BTN_CLOSE {
                        let pressed = (dis.itemState.0 & 0x0001) != 0;
                        let disabled = (dis.itemState.0 & 0x0004) != 0;
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            &close_label,
                            true,
                            pressed,
                            disabled,
                            theme.is_dark,
                            theme.bold_font,
                        );
                        return Some(LRESULT(1));
                    }
                    None
                }
                WM_COMMAND => {
                    if (wparam.0 & 0xFFFF) as i32 == ID_BTN_CLOSE {
                        let _ = DestroyWindow(hwnd);
                        return Some(LRESULT(0));
                    }
                    None
                }
                _ => None,
            }
        },
    );
}

/// Displays a clean 2-column Fluent Keyboard Shortcuts dialog with rounded keycap badges.
pub fn show_shortcuts_dialog(parent: HWND, is_dark: bool, dpi: u32, settings: &Settings) {
    let title = t("shortcuts.dialog.title").to_string();
    let heading = t("shortcuts.dialog.heading").to_string();
    let rows: Vec<(String, String)> = vec![
        (settings.shortcut_new_transfer.clone(), t("shortcuts.new_transfer").to_string()),
        (settings.shortcut_open_settings.clone(), t("shortcuts.open_settings").to_string()),
        (settings.shortcut_toggle_console.clone(), t("shortcuts.toggle_console").to_string()),
        (settings.shortcut_toggle_graph.clone(), t("shortcuts.toggle_graph").to_string()),
        (settings.shortcut_edit_path.clone(), t("shortcuts.edit_path").to_string()),
        ("Shift + ↑/↓/Pg".to_string(), t("shortcuts.shift_select").to_string()),
        ("Ctrl + A / Space".to_string(), t("shortcuts.select_all").to_string()),
        ("F2 / Del / F5".to_string(), t("shortcuts.file_ops").to_string()),
        ("F6 / Backspace".to_string(), t("shortcuts.pane_nav").to_string()),
        ("Ctrl+Z / Ctrl+F".to_string(), t("shortcuts.undo_search").to_string()),
        ("Ctrl+Shift+D".to_string(), t("menu.tools.dev_hud").to_string()),
    ];
    let close_label = t("job.close").to_string();
    let width_dip = 560;
    let height_dip = 490;

    run_fluent_modal(
        parent,
        &title,
        width_dip,
        height_dip,
        is_dark,
        dpi,
        |hwnd, theme| unsafe {
            let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let cls_btn = to_wide("BUTTON");
            let close_w = to_wide(&close_label);
            let btn_w = 116;
            let btn_h = 34;
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(close_w.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32)),
                theme.px(width_dip - 20 - btn_w),
                theme.px(height_dip - 50),
                theme.px(btn_w),
                theme.px(btn_h),
                Some(&hwnd),
                Some(&HMENU(ID_BTN_CLOSE as usize as *mut _)),
                inst,
                None,
            );
        },
        |hwnd, msg, wparam, lparam, theme: &FluentThemeResources| unsafe {
            let paint_shortcuts = |hdc: HDC| {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(hdc, &rc, theme.canvas_brush);

                let pal = if theme.is_dark {
                    crate::ui::theme::make_dark_palette()
                } else {
                    crate::ui::theme::make_light_palette()
                };
                let border_col = to_color_ref(pal.colors[ColorToken::BorderSubtle as usize]);
                let badge_border = to_color_ref(pal.colors[ColorToken::BorderControl as usize]);
                let pen = CreatePen(PS_SOLID, 1, border_col);
                let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                let old_br = SelectObject(hdc, HGDIOBJ(theme.surface_brush.0));
                let rad = theme.px(8);
                let _ = RoundRect(
                    hdc,
                    theme.px(16),
                    theme.px(14),
                    theme.px(width_dip - 16),
                    theme.px(height_dip - 62),
                    rad,
                    rad,
                );
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_br);
                let _ = DeleteObject(HGDIOBJ(pen.0));

                SetBkMode(hdc, TRANSPARENT);
                let old_font = SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                SetTextColor(hdc, theme.text_color);
                let mut hdr_rc = RECT {
                    left: theme.px(30),
                    top: theme.px(24),
                    right: theme.px(width_dip - 30),
                    bottom: theme.px(52),
                };
                draw_text_line(hdc, &heading, &mut hdr_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                let pill_pen = CreatePen(PS_SOLID, 1, badge_border);
                let row_h = 32;
                let start_y = 60;
                for (i, (key, desc)) in rows.iter().enumerate() {
                    let y = start_y + i as i32 * row_h;
                    let op = SelectObject(hdc, HGDIOBJ(pill_pen.0));
                    let ob = SelectObject(hdc, HGDIOBJ(theme.sunken_brush.0));
                    let _ = RoundRect(
                        hdc,
                        theme.px(30),
                        theme.px(y + 3),
                        theme.px(184),
                        theme.px(y + 27),
                        theme.px(5),
                        theme.px(5),
                    );
                    SelectObject(hdc, op);
                    SelectObject(hdc, ob);

                    SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                    SetTextColor(hdc, theme.accent_color);
                    let mut k_rc = RECT {
                        left: theme.px(34),
                        top: theme.px(y + 3),
                        right: theme.px(180),
                        bottom: theme.px(y + 27),
                    };
                    draw_text_line(hdc, key, &mut k_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

                    SelectObject(hdc, HGDIOBJ(theme.font.0));
                    SetTextColor(hdc, theme.text_color);
                    let mut d_rc = RECT {
                        left: theme.px(198),
                        top: theme.px(y + 3),
                        right: theme.px(width_dip - 30),
                        bottom: theme.px(y + 27),
                    };
                    draw_text_line(hdc, desc, &mut d_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                }
                let _ = DeleteObject(HGDIOBJ(pill_pen.0));
                SelectObject(hdc, old_font);
            };

            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    paint_shortcuts(hdc);
                    let _ = EndPaint(hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_PRINTCLIENT => {
                    paint_shortcuts(HDC(wparam.0 as *mut _));
                    Some(LRESULT(0))
                }
                WM_DRAWITEM => {
                    if lparam.0 == 0 {
                        return None;
                    }
                    let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    if dis.CtlID as i32 == ID_BTN_CLOSE {
                        let pressed = (dis.itemState.0 & 0x0001) != 0;
                        let disabled = (dis.itemState.0 & 0x0004) != 0;
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            &close_label,
                            true,
                            pressed,
                            disabled,
                            theme.is_dark,
                            theme.bold_font,
                        );
                        return Some(LRESULT(1));
                    }
                    None
                }
                WM_COMMAND => {
                    if (wparam.0 & 0xFFFF) as i32 == ID_BTN_CLOSE {
                        let _ = DestroyWindow(hwnd);
                        return Some(LRESULT(0));
                    }
                    None
                }
                _ => None,
            }
        },
    );
}

/// Pure-Rust QR Code Version 3 (29x29, ECC Level L, up to 53 bytes) matrix generator.
/// Returns a `29 * 29` row-major boolean grid (`true` = dark module).
pub fn generate_qr_v3(data: &[u8]) -> (usize, Vec<bool>) {
    const N: usize = 29;
    const DATA_CW: usize = 55;
    const ECC_CW: usize = 15;
    let payload = &data[..data.len().min(53)];

    let mut bits: Vec<u8> = Vec::with_capacity(DATA_CW * 8);
    let push_bits = |v: &mut Vec<u8>, val: u32, count: usize| {
        for i in (0..count).rev() {
            v.push(((val >> i) & 1) as u8);
        }
    };
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, payload.len() as u32, 8);
    for &b in payload {
        push_bits(&mut bits, b as u32, 8);
    }
    let cap = DATA_CW * 8;
    for _ in 0..4.min(cap.saturating_sub(bits.len())) {
        bits.push(0);
    }
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut codewords = Vec::with_capacity(DATA_CW + ECC_CW);
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        codewords.push(byte);
    }
    let pad = [0xECu8, 0x11u8];
    let mut pi = 0;
    while codewords.len() < DATA_CW {
        codewords.push(pad[pi & 1]);
        pi += 1;
    }

    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x = 1u16;
    for i in 0..255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
    }
    for i in 255..512 {
        exp[i] = exp[i - 255];
    }
    let gf_mul = |a: u8, b: u8| -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            exp[(log[a as usize] as usize) + (log[b as usize] as usize)]
        }
    };
    let mut gen = vec![1u8];
    for i in 0..ECC_CW {
        let mut next = vec![0u8; gen.len() + 1];
        for (j, &g) in gen.iter().enumerate() {
            next[j] ^= g;
            next[j + 1] ^= gf_mul(g, exp[i]);
        }
        gen = next;
    }
    let mut rem = vec![0u8; ECC_CW];
    for &b in &codewords {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ECC_CW - 1] = 0;
        for j in 0..ECC_CW {
            rem[j] ^= gf_mul(gen[j + 1], factor);
        }
    }
    codewords.extend_from_slice(&rem);

    let mut grid = vec![false; N * N];
    let mut reserved = vec![false; N * N];
    let set_mod = |g: &mut [bool], res: &mut [bool], r: i32, c: i32, dark: bool| {
        if r >= 0 && r < N as i32 && c >= 0 && c < N as i32 {
            let idx = r as usize * N + c as usize;
            g[idx] = dark;
            res[idx] = true;
        }
    };

    for &(fr, fc) in &[(0i32, 0i32), (0, (N - 7) as i32), ((N - 7) as i32, 0)] {
        for dr in -1..=7 {
            for dc in -1..=7 {
                let in_finder = (0..7).contains(&dr) && (0..7).contains(&dc);
                let dark = in_finder
                    && (dr == 0
                        || dr == 6
                        || dc == 0
                        || dc == 6
                        || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
                set_mod(&mut grid, &mut reserved, fr + dr, fc + dc, dark);
            }
        }
    }
    for dr in -2i32..=2 {
        for dc in -2i32..=2 {
            let dark = dr.abs().max(dc.abs()) != 1;
            set_mod(&mut grid, &mut reserved, 22 + dr, 22 + dc, dark);
        }
    }
    for i in 8..(N - 8) {
        let dark = i % 2 == 0;
        set_mod(&mut grid, &mut reserved, 6, i as i32, dark);
        set_mod(&mut grid, &mut reserved, i as i32, 6, dark);
    }
    set_mod(&mut grid, &mut reserved, (N - 8) as i32, 8, true);
    for i in 0..9 {
        if i != 6 {
            reserved[8 * N + i] = true;
            reserved[i * N + 8] = true;
        }
    }
    for i in (N - 8)..N {
        reserved[8 * N + i] = true;
        reserved[i * N + 8] = true;
    }

    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut col = (N as i32) - 1;
    let mut up = true;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..N {
            let r = if up { N - 1 - step } else { step };
            for dx in 0..2 {
                let c = (col - dx) as usize;
                let idx = r * N + c;
                if !reserved[idx] {
                    let bit = if bit_idx < total_bits {
                        ((codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    bit_idx += 1;
                    grid[idx] = bit ^ ((r + c) % 2 == 0);
                }
            }
        }
        col -= 2;
        up = !up;
    }

    let fmt: u16 = 0x77C4;
    let coords1 = [
        (8, 0), (8, 1), (8, 2), (8, 3), (8, 4), (8, 5), (8, 7), (8, 8),
        (7, 8), (5, 8), (4, 8), (3, 8), (2, 8), (1, 8), (0, 8),
    ];
    let coords2 = [
        (N - 1, 8), (N - 2, 8), (N - 3, 8), (N - 4, 8), (N - 5, 8), (N - 6, 8), (N - 7, 8),
        (8, N - 8), (8, N - 7), (8, N - 6), (8, N - 5), (8, N - 4), (8, N - 3), (8, N - 2), (8, N - 1),
    ];
    for i in 0..15 {
        let dark = ((fmt >> (14 - i)) & 1) != 0;
        let (r1, c1) = coords1[i];
        let (r2, c2) = coords2[i];
        grid[r1 * N + c1] = dark;
        grid[r2 * N + c2] = dark;
    }

    (N, grid)
}

/// Shows the Fluent LAN Web Phone Remote dialog with live URL, 6-digit PIN, and scannable QR code.
/// Returns `true` if the user clicked "Stop Phone Remote".
pub fn show_phone_remote_dialog(
    parent: HWND,
    url_with_pin: &str,
    pin: &str,
    is_dark: bool,
    dpi: u32,
) -> bool {
    let title = t("phone_remote.title").to_string();
    let hint = t("phone_remote.subtitle").to_string();
    let pin_text = format!("{}: {}", t("lan.remote.pin_label"), pin);
    let url_owned = url_with_pin.to_string();
    let copy_label = t("phone_remote.copy_url").to_string();
    let copied_label = t("phone_remote.copied").to_string();
    let stop_label = t("phone_remote.stop").to_string();
    let close_label = t("job.close").to_string();
    let (qr_n, qr_grid) = generate_qr_v3(url_with_pin.as_bytes());
    let mut stop_requested = false;
    let mut copied_state = false;
    let stop_ptr: *mut bool = &mut stop_requested;
    let copied_ptr: *mut bool = &mut copied_state;
    let mut copy_btn_hwnd = HWND::default();
    let copy_btn_ptr: *mut HWND = &mut copy_btn_hwnd;

    let width_dip = 480;
    let height_dip = 532;

    run_fluent_modal(
        parent,
        &title,
        width_dip,
        height_dip,
        is_dark,
        dpi,
        |hwnd, theme| unsafe {
            let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let cls_btn = to_wide("BUTTON");
            let copy_w = to_wide(&copy_label);
            let stop_w = to_wide(&stop_label);
            let close_w = to_wide(&close_label);

            for (id, wtext, x, w) in [
                (ID_BTN_COPY_URL, &copy_w, 20, 128),
                (ID_BTN_STOP_REMOTE, &stop_w, 158, 154),
                (ID_BTN_CLOSE, &close_w, 322, 118),
            ] {
                if let Ok(bh) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR::from_raw(cls_btn.as_ptr()),
                    PCWSTR::from_raw(wtext.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32)),
                    theme.px(x),
                    theme.px(height_dip - 52),
                    theme.px(w),
                    theme.px(34),
                    Some(&hwnd),
                    Some(&HMENU(id as usize as *mut _)),
                    inst,
                    None,
                ) {
                    if id == ID_BTN_COPY_URL {
                        *copy_btn_ptr = bh;
                    }
                }
            }
        },
        |hwnd, msg, wparam, lparam, theme: &FluentThemeResources| unsafe {
            let paint_qr = |hdc: HDC| {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(hdc, &rc, theme.canvas_brush);

                // Top instruction heading (multi-line wrapped + DT_NOPREFIX so '&' never turns into '_').
                SetBkMode(hdc, TRANSPARENT);
                let old_font = SelectObject(hdc, HGDIOBJ(theme.font.0));
                SetTextColor(hdc, theme.text_color);
                let mut hint_rc = RECT {
                    left: theme.px(24),
                    top: theme.px(14),
                    right: rc.right - theme.px(24),
                    bottom: theme.px(56),
                };
                draw_text_line(
                    hdc,
                    &hint,
                    &mut hint_rc,
                    DT_CENTER | windows::Win32::Graphics::Gdi::DT_WORDBREAK | DT_NOPREFIX,
                );

                // Crisp white quiet-zone card + QR modules centered.
                let cell = theme.px(8).max(4);
                let quiet = cell * 2;
                let qr_px = qr_n as i32 * cell;
                let box_w = qr_px + quiet * 2;
                let bx = (rc.right - box_w) / 2;
                let by = theme.px(64);
                let white_br = CreateSolidBrush(COLORREF(0x00FF_FFFF));
                let black_br = CreateSolidBrush(COLORREF(0x0000_0000));
                let box_rc = RECT {
                    left: bx,
                    top: by,
                    right: bx + box_w,
                    bottom: by + box_w,
                };
                FillRect(hdc, &box_rc, white_br);
                for r in 0..qr_n {
                    for c in 0..qr_n {
                        if qr_grid[r * qr_n + c] {
                            let mr = RECT {
                                left: bx + quiet + c as i32 * cell,
                                top: by + quiet + r as i32 * cell,
                                right: bx + quiet + (c as i32 + 1) * cell,
                                bottom: by + quiet + (r as i32 + 1) * cell,
                            };
                            FillRect(hdc, &mr, black_br);
                        }
                    }
                }
                let _ = DeleteObject(HGDIOBJ(white_br.0));
                let _ = DeleteObject(HGDIOBJ(black_br.0));

                // PIN and full URL below QR code (never clipped!).
                let info_top = by + box_w + theme.px(16);
                SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                SetTextColor(hdc, theme.accent_color);
                let mut pin_rc = RECT {
                    left: theme.px(20),
                    top: info_top,
                    right: rc.right - theme.px(20),
                    bottom: info_top + theme.px(24),
                };
                draw_text_line(hdc, &pin_text, &mut pin_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

                SelectObject(hdc, HGDIOBJ(theme.font.0));
                SetTextColor(hdc, theme.muted_color);
                let mut url_rc = RECT {
                    left: theme.px(16),
                    top: info_top + theme.px(26),
                    right: rc.right - theme.px(16),
                    bottom: info_top + theme.px(52),
                };
                draw_text_line(hdc, &url_owned, &mut url_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                SelectObject(hdc, old_font);
            };

            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    paint_qr(hdc);
                    let _ = EndPaint(hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_PRINTCLIENT => {
                    paint_qr(HDC(wparam.0 as *mut _));
                    Some(LRESULT(0))
                }
                WM_DRAWITEM => {
                    if lparam.0 == 0 {
                        return None;
                    }
                    let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    let id = dis.CtlID as i32;
                    let pressed = (dis.itemState.0 & 0x0001) != 0;
                    let disabled = (dis.itemState.0 & 0x0004) != 0;
                    let (lbl, primary) = match id {
                        ID_BTN_COPY_URL => (
                            if *copied_ptr {
                                copied_label.as_str()
                            } else {
                                copy_label.as_str()
                            },
                            false,
                        ),
                        ID_BTN_STOP_REMOTE => (stop_label.as_str(), false),
                        ID_BTN_CLOSE => (close_label.as_str(), true),
                        _ => return None,
                    };
                    draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        lbl,
                        primary,
                        pressed,
                        disabled,
                        theme.is_dark,
                        if primary { theme.bold_font } else { theme.font },
                    );
                    Some(LRESULT(1))
                }
                WM_COMMAND => {
                    let id = (wparam.0 & 0xFFFF) as i32;
                    match id {
                        ID_BTN_COPY_URL => {
                            let wide = to_wide(&url_owned);
                            if windows::Win32::System::DataExchange::OpenClipboard(hwnd).is_ok() {
                                let _ = windows::Win32::System::DataExchange::EmptyClipboard();
                                let bytes = wide.len() * std::mem::size_of::<u16>();
                                if let Ok(hmem) = windows::Win32::System::Memory::GlobalAlloc(
                                    windows::Win32::System::Memory::GHND,
                                    bytes,
                                ) {
                                    let ptr =
                                        windows::Win32::System::Memory::GlobalLock(hmem) as *mut u16;
                                    if !ptr.is_null() {
                                        std::ptr::copy_nonoverlapping(
                                            wide.as_ptr(),
                                            ptr,
                                            wide.len(),
                                        );
                                        let _ = windows::Win32::System::Memory::GlobalUnlock(hmem);
                                        let _ =
                                            windows::Win32::System::DataExchange::SetClipboardData(
                                                13, // CF_UNICODETEXT
                                                windows::Win32::Foundation::HANDLE(hmem.0),
                                            );
                                    }
                                }
                                let _ = windows::Win32::System::DataExchange::CloseClipboard();
                            }
                            *copied_ptr = true;
                            if !(*copy_btn_ptr).is_invalid() {
                                let _ = InvalidateRect(*copy_btn_ptr, None, true);
                            }
                            Some(LRESULT(0))
                        }
                        ID_BTN_STOP_REMOTE => {
                            *stop_ptr = true;
                            let _ = DestroyWindow(hwnd);
                            Some(LRESULT(0))
                        }
                        ID_BTN_CLOSE => {
                            let _ = DestroyWindow(hwnd);
                            Some(LRESULT(0))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        },
    );

    stop_requested
}

const ID_BTN_RECV_OPEN_FOLDER: i32 = 5211;
const ID_BTN_RECV_OPEN_ITEM: i32 = 5212;
const ID_BTN_RECV_CLOSE: i32 = 5213;
const ID_BTN_RECV_SEND_BACK: i32 = 5215;
const ID_LIST_RECV_ITEMS: i32 = 5214;

fn format_recv_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn shell_open_path(hwnd: HWND, path: &std::path::Path) {
    let verb = to_wide("open");
    let target = to_wide(&path.to_string_lossy());
    unsafe {
        let _ = windows::Win32::UI::Shell::ShellExecuteW(
            hwnd,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Computes the pixel width for the SHA-256 verified pill badge from its measured text width
/// so localized strings (including CJK and German) never clip inside the pill.
pub fn compute_verified_badge_width_px(
    measured_text_px: i32,
    pad_x_px: i32,
    min_w_px: i32,
    max_w_px: i32,
) -> i32 {
    let needed = measured_text_px.max(0).saturating_add(pad_x_px.max(0) * 2);
    let upper = max_w_px.max(min_w_px);
    needed.clamp(min_w_px, upper)
}

/// Two offset rectangles: the per-row "copy path" affordance of the received-files list.
unsafe fn draw_received_copy_glyph(hdc: HDC, cx: i32, cy: i32, size: i32, color: COLORREF) {
    let s = size.max(8);
    let brush = CreateSolidBrush(color);
    let back = RECT {
        left: cx - s / 2 + 3,
        top: cy - s / 2,
        right: cx + s / 2,
        bottom: cy + s / 2 - 3,
    };
    let front = RECT {
        left: cx - s / 2,
        top: cy - s / 2 + 3,
        right: cx + s / 2 - 3,
        bottom: cy + s / 2,
    };
    let _ = FrameRect(hdc, &back, brush);
    let _ = FrameRect(hdc, &front, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn draw_fluent_item_glyph(
    hdc: HDC,
    x: i32,
    y: i32,
    size: i32,
    is_dir: bool,
    is_dark: bool,
) {
    let s = size.max(12);
    if is_dir {        let tab_col = COLORREF(0x0000_B9FF); // RGB(255, 185, 0) Fluent folder tab
        let body_col = COLORREF(0x003B_C8FF); // RGB(255, 200, 59) Fluent folder body
        let border_col = COLORREF(0x0000_95E0);
        let tab_br = CreateSolidBrush(tab_col);
        let body_br = CreateSolidBrush(body_col);
        let pen = CreatePen(PS_SOLID, 1, border_col);
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let ob = SelectObject(hdc, HGDIOBJ(tab_br.0));
        let _ = RoundRect(hdc, x, y + s / 8, x + (s * 5) / 10, y + (s * 5) / 10, 3, 3);
        let _ = SelectObject(hdc, HGDIOBJ(body_br.0));
        let _ = RoundRect(hdc, x, y + (s * 3) / 10, x + s, y + (s * 9) / 10, 3, 3);
        let _ = SelectObject(hdc, op);
        let _ = SelectObject(hdc, ob);
        let _ = DeleteObject(HGDIOBJ(tab_br.0));
        let _ = DeleteObject(HGDIOBJ(body_br.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    } else {
        let fill_col = if is_dark {
            COLORREF(0x0038_3838)
        } else {
            // A near-white page (#FAFAFA) on the white dialog card made file rows look blank in
            // light mode; use a warm accent-tinted page with a visible border instead.
            COLORREF(0x00FF_F4E4)
        };
        let stroke_col = if is_dark {
            COLORREF(0x00B8_B8B8)
        } else {
            COLORREF(0x00B8_7A2A)
        };
        let accent_line = if is_dark {
            COLORREF(0x00FF_C24C)
        } else {
            COLORREF(0x00BD_6C0F)
        };
        let fill_br = CreateSolidBrush(fill_col);
        let pen = CreatePen(PS_SOLID, 1, stroke_col);
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let ob = SelectObject(hdc, HGDIOBJ(fill_br.0));
        let left = x + s / 8;
        let right = x + s - s / 8;
        let top = y + s / 10;
        let bottom = y + s - s / 10;
        let _ = RoundRect(hdc, left, top, right, bottom, 3, 3);
        let line_pen = CreatePen(PS_SOLID, 1, accent_line);
        let _ = SelectObject(hdc, HGDIOBJ(line_pen.0));
        let lx = left + (right - left) / 5;
        let rx = right - (right - left) / 5;
        for row_idx in 0..3 {
            let ly = top + ((bottom - top) * (row_idx + 2)) / 6;
            let end_x = if row_idx == 2 {
                lx + ((rx - lx) * 2) / 3
            } else {
                rx
            };
            let _ = MoveToEx(hdc, lx, ly, None);
            let _ = LineTo(hdc, end_x, ly);
        }
        let _ = SelectObject(hdc, op);
        let _ = SelectObject(hdc, ob);
        let _ = DeleteObject(HGDIOBJ(fill_br.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(line_pen.0));
    }
}

/// One visible row of the received-files tree-list. Kept as an owned model so the dialog can draw
/// it with explicit colors and copy its path without depending on a raw pointer into a stack `Vec`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecvRow {
    path: PathBuf,
    name: String,
    size_text: String,
    is_dir: bool,
    depth: u8,
    node_idx: usize,
    expandable: bool,
    expanded: bool,
}

#[derive(Debug, Clone)]
struct RecvNode {
    path: PathBuf,
    name: String,
    size_text: String,
    is_dir: bool,
    expanded: bool,
    children_loaded: bool,
    children: Vec<RecvRow>,
}

/// Expandable tree model backing the Received Files modal.
#[derive(Debug, Clone)]
struct RecvTree {
    nodes: Vec<RecvNode>,
    folder_label: String,
}

fn collect_folder_children_from_disk(dir: &Path, node_idx: usize, limit: usize) -> Vec<RecvRow> {
    let mut stack = vec![dir.to_path_buf()];
    let mut out = Vec::new();
    while let Some(cur) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&cur) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for path in entries {
            if out.len() >= limit {
                break;
            }
            let meta = std::fs::metadata(&path).ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            if is_dir {
                stack.push(path);
                continue;
            }
            let rel = path
                .strip_prefix(dir)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| {
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                });
            let size_text = meta
                .map(|m| format_recv_size(m.len()))
                .unwrap_or_else(|| "—".to_string());
            out.push(RecvRow {
                path,
                name: if rel.trim().is_empty() {
                    "(unknown item)".to_string()
                } else {
                    rel
                },
                size_text,
                is_dir: false,
                depth: 1,
                node_idx,
                expandable: false,
                expanded: false,
            });
        }
        if out.len() >= limit {
            break;
        }
    }
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

impl RecvTree {
    fn build(receive_dir: &Path, items: &[PathBuf], folder_label: &str) -> Self {
        let mut nodes: Vec<RecvNode> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut folder_map: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();

        for p in items {
            let full = if p.is_absolute() {
                p.clone()
            } else {
                receive_dir.join(p)
            };
            let key = full.to_string_lossy().to_ascii_lowercase();
            if !seen.insert(key) {
                continue;
            }

            // If this received file lives inside a subdirectory of `receive_dir`
            // (e.g. `<receive_dir>/MyFolder/a.txt`), group it under an expandable `MyFolder` node.
            if let Ok(rel) = full.strip_prefix(receive_dir) {
                let comps: Vec<String> = rel
                    .components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect();
                if comps.len() >= 2 {
                    let top_name = comps[0].clone();
                    let top_key = top_name.to_ascii_lowercase();
                    let folder_path = receive_dir.join(&top_name);
                    let node_idx = if let Some(&idx) = folder_map.get(&top_key) {
                        idx
                    } else {
                        let idx = nodes.len();
                        folder_map.insert(top_key, idx);
                        nodes.push(RecvNode {
                            path: folder_path,
                            name: top_name,
                            size_text: folder_label.to_string(),
                            is_dir: true,
                            expanded: false,
                            children_loaded: true,
                            children: Vec::new(),
                        });
                        idx
                    };
                    let meta = std::fs::metadata(&full).ok();
                    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                    if !is_dir {
                        let child_rel = comps[1..].join("/");
                        let size_text = meta
                            .map(|m| format_recv_size(m.len()))
                            .unwrap_or_else(|| "—".to_string());
                        nodes[node_idx].children.push(RecvRow {
                            path: full,
                            name: child_rel,
                            size_text,
                            is_dir: false,
                            depth: 1,
                            node_idx,
                            expandable: false,
                            expanded: false,
                        });
                    }
                    continue;
                }
            }

            let meta = std::fs::metadata(&full).ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size_text = if is_dir {
                folder_label.to_string()
            } else {
                meta.map(|m| format_recv_size(m.len()))
                    .unwrap_or_else(|| "—".to_string())
            };
            let mut name = full
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| full.to_string_lossy().into_owned());
            if name.trim().is_empty() {
                name = full.to_string_lossy().into_owned();
            }
            if name.trim().is_empty() {
                name = "(unknown item)".to_string();
            }
            if is_dir {
                let top_key = name.to_ascii_lowercase();
                if folder_map.contains_key(&top_key) {
                    continue;
                }
                let idx = nodes.len();
                folder_map.insert(top_key, idx);
                nodes.push(RecvNode {
                    path: full,
                    name,
                    size_text,
                    is_dir: true,
                    expanded: false,
                    children_loaded: false,
                    children: Vec::new(),
                });
            } else {
                nodes.push(RecvNode {
                    path: full,
                    name,
                    size_text,
                    is_dir: false,
                    expanded: false,
                    children_loaded: true,
                    children: Vec::new(),
                });
            }
        }

        // Refresh folder item counts and auto-expand a single small folder (<= 10 files)
        // so users immediately see what arrived.
        let single_folder = nodes.len() == 1 && nodes[0].is_dir;
        for node in &mut nodes {
            if node.is_dir && !node.children.is_empty() {
                node.size_text = format!("{} ({})", folder_label, node.children.len());
                if single_folder && node.children.len() <= 10 {
                    node.expanded = true;
                }
            }
        }

        if nodes.is_empty() {
            let mut fallback = receive_dir.to_string_lossy().into_owned();
            if fallback.trim().is_empty() {
                fallback = "(unknown item)".to_string();
            }
            nodes.push(RecvNode {
                path: receive_dir.to_path_buf(),
                name: fallback,
                size_text: folder_label.to_string(),
                is_dir: true,
                expanded: false,
                children_loaded: false,
                children: Vec::new(),
            });
        }

        Self {
            nodes,
            folder_label: folder_label.to_string(),
        }
    }

    fn visible_rows(&self) -> Vec<RecvRow> {
        let mut out = Vec::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            out.push(RecvRow {
                path: node.path.clone(),
                name: node.name.clone(),
                size_text: node.size_text.clone(),
                is_dir: node.is_dir,
                depth: 0,
                node_idx: idx,
                expandable: node.is_dir,
                expanded: node.expanded,
            });
            if node.is_dir && node.expanded {
                out.extend(node.children.iter().cloned());
            }
        }
        out
    }

    fn toggle_node(&mut self, node_idx: usize) -> bool {
        let Some(node) = self.nodes.get_mut(node_idx) else {
            return false;
        };
        if !node.is_dir {
            return false;
        }
        if !node.children_loaded {
            node.children = collect_folder_children_from_disk(&node.path, node_idx, 500);
            node.children_loaded = true;
            if !node.children.is_empty() {
                node.size_text = format!("{} ({})", self.folder_label, node.children.len());
            }
        }
        node.expanded = !node.expanded;
        true
    }

    fn top_level_paths(&self) -> Vec<PathBuf> {
        self.nodes.iter().map(|n| n.path.clone()).collect()
    }
}

/// Builds the deduplicated received-files rows (fallback: the receive folder itself).
#[cfg(test)]
fn build_received_rows(receive_dir: &Path, items: &[PathBuf], folder_label: &str) -> Vec<RecvRow> {
    RecvTree::build(receive_dir, items, folder_label).visible_rows()
}

/// Shows a Fluent dark/light modal listing all received P2P files and folders on the target PC.
pub fn show_p2p_received_dialog(
    parent: HWND,
    receive_dir: &std::path::Path,
    items: &[std::path::PathBuf],
    verified: bool,
    is_dark: bool,
    dpi: u32,
) -> Option<Vec<std::path::PathBuf>> {
    // A destroyed owner must never host a modal: `CreateWindowExW` would create an unowned
    // top-level popup that survives the caller's window, and its `WM_COMMAND` handlers would
    // then operate on a dead window tree.
    if parent.is_invalid() || unsafe { !IsWindow(parent).as_bool() } {
        return None;
    }
    let title = t("lan.received_dialog.title").to_string();
    let subtitle = fill_template(
        t("lan.received_dialog.subtitle"),
        &[&receive_dir.to_string_lossy()],
    );
    let open_folder_lbl = t("lan.received_dialog.open_folder").to_string();
    let open_item_lbl = t("lan.received_dialog.open_item").to_string();
    let close_lbl = t("lan.received_dialog.close").to_string();
    let send_back_lbl = t("lan.received_dialog.send_back").to_string();
    let verified_lbl = t("lan.received_dialog.verified").to_string();
    let folder_lbl = t("lan.received_dialog.folder").to_string();

    // Build deduplicated expandable tree; if items list is empty, fall back to receive_dir.
    let initial_tree = RecvTree::build(receive_dir, items, &folder_lbl);
    let initial_rows = initial_tree.visible_rows();
    let tree: Arc<Mutex<RecvTree>> = Arc::new(Mutex::new(initial_tree));
    let rows: Arc<Mutex<Vec<RecvRow>>> = Arc::new(Mutex::new(initial_rows));
    let recv_dir_owned = receive_dir.to_path_buf();
    let mut list_hwnd = HWND::default();
    let list_hwnd_ptr = &mut list_hwnd as *mut HWND;
    let mut btn_folder_hwnd = HWND::default();
    let btn_folder_ptr = &mut btn_folder_hwnd as *mut HWND;
    let mut btn_item_hwnd = HWND::default();
    let btn_item_ptr = &mut btn_item_hwnd as *mut HWND;
    let mut btn_close_hwnd = HWND::default();
    let btn_close_ptr = &mut btn_close_hwnd as *mut HWND;
    let mut btn_back_hwnd = HWND::default();
    let btn_back_ptr = &mut btn_back_hwnd as *mut HWND;
    let send_back: Arc<Mutex<Option<Vec<std::path::PathBuf>>>> = Arc::new(Mutex::new(None));
    let send_back_for_cmd = Arc::clone(&send_back);

    let width_dip = 580;
    let height_dip = 440;

    let layout_children = |hwnd: HWND, theme: &FluentThemeResources| unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(theme.px(420));
        let h = (rc.bottom - rc.top).max(theme.px(300));
        let pad = theme.px(24);
        let card_top = theme.px(80);
        let footer_h = theme.px(66);
        let card_bottom = (h - footer_h).max(card_top + theme.px(80));
        let inset = theme.px(4);

        if !(*list_hwnd_ptr).is_invalid() {
            let _ = MoveWindow(
                *list_hwnd_ptr,
                pad + inset,
                card_top + inset,
                (w - pad * 2 - inset * 2).max(theme.px(120)),
                (card_bottom - card_top - inset * 2).max(theme.px(60)),
                true,
            );
        }

        let btn_h = theme.px(34);
        let btn_y = h - theme.px(50);
        let gap = theme.px(10);
        let back_w = theme.px(140);
        let open_folder_w = theme.px(118);
        let open_item_w = theme.px(118);
        let close_w = theme.px(84);

        if !(*btn_folder_ptr).is_invalid() {
            let _ = MoveWindow(*btn_folder_ptr, pad, btn_y, open_folder_w, btn_h, true);
        }
        if !(*btn_item_ptr).is_invalid() {
            let _ = MoveWindow(
                *btn_item_ptr,
                pad + open_folder_w + gap,
                btn_y,
                open_item_w,
                btn_h,
                true,
            );
        }
        if !(*btn_back_ptr).is_invalid() {
            let _ = MoveWindow(
                *btn_back_ptr,
                pad + open_folder_w + open_item_w + gap * 2,
                btn_y,
                back_w,
                btn_h,
                true,
            );
        }
        if !(*btn_close_ptr).is_invalid() {
            let _ = MoveWindow(
                *btn_close_ptr,
                (w - pad - close_w).max(
                    pad + open_folder_w + open_item_w + back_w + gap * 3,
                ),
                btn_y,
                close_w,
                btn_h,
                true,
            );
        }
    };

    run_fluent_modal_ex(
        parent,
        &title,
        width_dip,
        height_dip,
        is_dark,
        dpi,
        true,
        |hwnd, theme| unsafe {
            let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let cls_list = to_wide("LISTBOX");
            let cls_btn = to_wide("BUTTON");

            if let Ok(lb) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_list.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_VSCROLL.0
                        | WS_TABSTOP.0
                        | (LBS_OWNERDRAWFIXED as u32)
                        | (LBS_HASSTRINGS as u32)
                        | (LBS_NOTIFY as u32)
                        | (LBS_NOINTEGRALHEIGHT as u32),
                ),
                theme.px(28),
                theme.px(84),
                theme.px(width_dip - 56),
                theme.px(height_dip - 154),
                Some(&hwnd),
                Some(&HMENU(ID_LIST_RECV_ITEMS as usize as *mut _)),
                inst,
                None,
            ) {
                *list_hwnd_ptr = lb;
                apply_dark_scrollbar_theme(lb, theme.is_dark);
                let _ = SendMessageW(lb, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                let names: Vec<String> = rows
                    .lock()
                    .map(|rows| rows.iter().map(|row| row.name.clone()).collect())
                    .unwrap_or_default();
                for name in &names {
                    let w = to_wide(name);
                    let _ = SendMessageW(lb, LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
                }
                let _ = SendMessageW(lb, LB_SETCURSEL, WPARAM(0), LPARAM(0));
            }

            let btn_y = theme.px(height_dip - 50);
            let btn_h = theme.px(34);
            let btn_style =
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32));
            let open_folder_w = to_wide(&open_folder_lbl);
            let open_item_w = to_wide(&open_item_lbl);
            let close_w = to_wide(&close_lbl);
            let send_back_w = to_wide(&send_back_lbl);

            if let Ok(b) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(open_folder_w.as_ptr()),
                btn_style,
                theme.px(24),
                btn_y,
                theme.px(118),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_OPEN_FOLDER as usize as *mut _)),
                inst,
                None,
            ) {
                *btn_folder_ptr = b;
            }
            if let Ok(b) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(open_item_w.as_ptr()),
                btn_style,
                theme.px(152),
                btn_y,
                theme.px(118),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_OPEN_ITEM as usize as *mut _)),
                inst,
                None,
            ) {
                *btn_item_ptr = b;
            }
            if let Ok(b) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(send_back_w.as_ptr()),
                btn_style,
                theme.px(280),
                btn_y,
                theme.px(140),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_SEND_BACK as usize as *mut _)),
                inst,
                None,
            ) {
                *btn_back_ptr = b;
            }
            if let Ok(b) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(close_w.as_ptr()),
                btn_style,
                theme.px(width_dip - 108),
                btn_y,
                theme.px(84),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_CLOSE as usize as *mut _)),
                inst,
                None,
            ) {
                *btn_close_ptr = b;
            }
            layout_children(hwnd, theme);
        },
        |hwnd, msg, wparam, lparam, theme| unsafe {
            match msg {
                WM_GETMINMAXINFO => {
                    if lparam.0 != 0 {
                        let mmi = &mut *(lparam.0
                            as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO);
                        mmi.ptMinTrackSize.x = theme.px(540);
                        mmi.ptMinTrackSize.y = theme.px(320);
                    }
                    Some(LRESULT(0))
                }
                WM_SIZE => {
                    layout_children(hwnd, theme);
                    let _ = InvalidateRect(hwnd, None, true);
                    Some(LRESULT(0))
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, theme.canvas_brush);
                    SetBkMode(hdc, TRANSPARENT);

                    let pad = theme.px(24);
                    let old = SelectObject(hdc, HGDIOBJ(theme.bold_font.0));

                    // Measure SHA-256 verified pill dynamically so text never clips in any language/DPI.
                    let mut title_right = rc.right - pad;
                    if verified {
                        let mut calc = RECT::default();
                        let mut vw: Vec<u16> = verified_lbl.encode_utf16().collect();
                        let _ = DrawTextW(
                            hdc,
                            &mut vw,
                            &mut calc,
                            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                        );
                        let badge_w = compute_verified_badge_width_px(
                            calc.right - calc.left,
                            theme.px(14),
                            theme.px(110),
                            ((rc.right - rc.left) / 2).max(theme.px(160)),
                        );
                        let badge_rc = RECT {
                            left: (rc.right - pad - badge_w).max(pad + theme.px(120)),
                            top: theme.px(16),
                            right: rc.right - pad,
                            bottom: theme.px(42),
                        };
                        title_right = badge_rc.left - theme.px(12);

                        let (bg_col, bd_col, txt_col) = if theme.is_dark {
                            (
                                COLORREF(0x0024_321E), // soft dark emerald pill fill
                                COLORREF(0x0049_7D38), // subtle emerald border
                                COLORREF(0x005F_CB6C), // crisp Fluent green text
                            )
                        } else {
                            (
                                COLORREF(0x00DD_F6DF),
                                COLORREF(0x008E_C68E),
                                COLORREF(0x0010_7C10),
                            )
                        };
                        let bg_br = CreateSolidBrush(bg_col);
                        let pen = CreatePen(PS_SOLID, 1, bd_col);
                        let op = SelectObject(hdc, HGDIOBJ(pen.0));
                        let ob = SelectObject(hdc, HGDIOBJ(bg_br.0));
                        let rad = theme.px(12);
                        let _ = RoundRect(
                            hdc,
                            badge_rc.left,
                            badge_rc.top,
                            badge_rc.right,
                            badge_rc.bottom,
                            rad,
                            rad,
                        );
                        let _ = SelectObject(hdc, op);
                        let _ = SelectObject(hdc, ob);
                        let _ = DeleteObject(HGDIOBJ(pen.0));
                        let _ = DeleteObject(HGDIOBJ(bg_br.0));

                        SetTextColor(hdc, txt_col);
                        let mut btr = badge_rc;
                        draw_text_line(
                            hdc,
                            &verified_lbl,
                            &mut btr,
                            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                        );
                    }

                    SetTextColor(hdc, theme.text_color);
                    let mut tr = RECT {
                        left: pad,
                        top: theme.px(15),
                        right: title_right.max(pad + theme.px(80)),
                        bottom: theme.px(44),
                    };
                    draw_text_line(
                        hdc,
                        &title,
                        &mut tr,
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );

                    let _ = SelectObject(hdc, HGDIOBJ(theme.font.0));
                    SetTextColor(hdc, theme.muted_color);
                    let mut sr = RECT {
                        left: pad,
                        top: theme.px(48),
                        right: rc.right - pad,
                        bottom: theme.px(72),
                    };
                    draw_text_line(
                        hdc,
                        &subtitle,
                        &mut sr,
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS | DT_NOPREFIX,
                    );

                    // Rounded Fluent card container framing the owner-drawn list.
                    let card_top = theme.px(80);
                    let card_bottom = (rc.bottom - theme.px(66)).max(card_top + theme.px(80));
                    let pal = if theme.is_dark {
                        crate::ui::theme::make_dark_palette()
                    } else {
                        crate::ui::theme::make_light_palette()
                    };
                    let border_col = to_color_ref(pal.colors[ColorToken::BorderSubtle as usize]);
                    let pen = CreatePen(PS_SOLID, 1, border_col);
                    let op = SelectObject(hdc, HGDIOBJ(pen.0));
                    let ob = SelectObject(hdc, HGDIOBJ(theme.surface_brush.0));
                    let card_rad = theme.px(8);
                    let _ = RoundRect(
                        hdc,
                        pad,
                        card_top,
                        rc.right - pad,
                        card_bottom,
                        card_rad,
                        card_rad,
                    );
                    let _ = SelectObject(hdc, op);
                    let _ = SelectObject(hdc, ob);
                    let _ = DeleteObject(HGDIOBJ(pen.0));

                    let _ = SelectObject(hdc, old);
                    let _ = EndPaint(hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_MEASUREITEM => {
                    if lparam.0 == 0 {
                        return None;
                    }
                    let mis =
                        &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                    mis.itemHeight = theme.px(38) as u32;
                    Some(LRESULT(1))
                }
                WM_CTLCOLORLISTBOX => {
                    let hdc = HDC(wparam.0 as *mut _);
                    SetBkColor(hdc, theme.surface_color);
                    SetTextColor(hdc, theme.text_color);
                    Some(LRESULT(theme.surface_brush.0 as isize))
                }
                WM_DRAWITEM => {
                    if lparam.0 == 0 {
                        return None;
                    }
                    let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    if dis.CtlID == ID_LIST_RECV_ITEMS as u32 {
                        let hdc = dis.hDC;
                        if hdc.is_invalid() {
                            return Some(LRESULT(1));
                        }
                        let selected =
                            (dis.itemState.0 & windows::Win32::UI::Controls::ODS_SELECTED.0) != 0;
                        FillRect(hdc, &dis.rcItem, theme.surface_brush);
                        if selected {
                            let pill = RECT {
                                left: dis.rcItem.left + theme.px(4),
                                top: dis.rcItem.top + theme.px(2),
                                right: dis.rcItem.right - theme.px(4),
                                bottom: dis.rcItem.bottom - theme.px(2),
                            };
                            // Subtle Fluent selection surface + left 3-DIP rounded Accent indicator bar.
                            let sel_fill = if theme.is_dark {
                                COLORREF(0x0042_3932)
                            } else {
                                COLORREF(0x00FB_F1E5)
                            };
                            let sel_border = if theme.is_dark {
                                COLORREF(0x0058_4C40)
                            } else {
                                COLORREF(0x00E4_C8A6)
                            };
                            let sel_br = CreateSolidBrush(sel_fill);
                            let pen = CreatePen(PS_SOLID, 1, sel_border);
                            let op = SelectObject(hdc, HGDIOBJ(pen.0));
                            let ob = SelectObject(hdc, HGDIOBJ(sel_br.0));
                            let _ = RoundRect(
                                hdc,
                                pill.left,
                                pill.top,
                                pill.right,
                                pill.bottom,
                                theme.px(6),
                                theme.px(6),
                            );
                            let _ = SelectObject(hdc, op);
                            let _ = SelectObject(hdc, ob);
                            let _ = DeleteObject(HGDIOBJ(pen.0));
                            let _ = DeleteObject(HGDIOBJ(sel_br.0));

                            let bar_pen = CreatePen(PS_SOLID, 1, theme.accent_color);
                            let op2 = SelectObject(hdc, HGDIOBJ(bar_pen.0));
                            let ob2 = SelectObject(hdc, HGDIOBJ(theme.accent_brush.0));
                            let bar_w = theme.px(3).max(3);
                            let bar_vpad = theme.px(7);
                            let _ = RoundRect(
                                hdc,
                                pill.left + theme.px(3),
                                pill.top + bar_vpad,
                                pill.left + theme.px(3) + bar_w,
                                pill.bottom - bar_vpad,
                                bar_w,
                                bar_w,
                            );
                            let _ = SelectObject(hdc, op2);
                            let _ = SelectObject(hdc, ob2);
                            let _ = DeleteObject(HGDIOBJ(bar_pen.0));
                        }
                        let row = rows
                            .lock()
                            .ok()
                            .and_then(|rows| rows.get(dis.itemID as usize).cloned());
                        if let Some(row) = row {
                            let indent = if row.depth > 0 { theme.px(22) } else { 0 };
                            let chevron_slot = theme.px(16);
                            let chevron_x = dis.rcItem.left + theme.px(12) + indent;
                            let icon_sz = theme.px(16);
                            let icon_x = chevron_x + chevron_slot + theme.px(2);
                            let icon_y =
                                dis.rcItem.top + ((dis.rcItem.bottom - dis.rcItem.top) - icon_sz) / 2;
                            SetBkMode(hdc, TRANSPARENT);
                            if row.expandable {
                                let old_f = SelectObject(hdc, HGDIOBJ(theme.font.0));
                                SetTextColor(
                                    hdc,
                                    if selected {
                                        theme.text_color
                                    } else {
                                        theme.muted_color
                                    },
                                );
                                let mut chev_rc = RECT {
                                    left: chevron_x,
                                    top: dis.rcItem.top,
                                    right: chevron_x + chevron_slot,
                                    bottom: dis.rcItem.bottom,
                                };
                                draw_text_line(
                                    hdc,
                                    if row.expanded { "▾" } else { "▸" },
                                    &mut chev_rc,
                                    DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                                );
                                let _ = SelectObject(hdc, old_f);
                            }
                            draw_fluent_item_glyph(
                                hdc,
                                icon_x,
                                icon_y,
                                icon_sz,
                                row.is_dir,
                                theme.is_dark,
                            );

                            let old = SelectObject(
                                hdc,
                                HGDIOBJ(if selected { theme.bold_font.0 } else { theme.font.0 }),
                            );
                            SetTextColor(hdc, theme.text_color);
                            // Reserve the size column and the copy-path affordance on the right.
                            let copy_w = theme.px(30);
                            let size_w = theme.px(96);
                            let mut nr = RECT {
                                left: icon_x + icon_sz + theme.px(10),
                                top: dis.rcItem.top,
                                right: (dis.rcItem.right - copy_w - size_w)
                                    .max(icon_x + icon_sz + theme.px(14)),
                                bottom: dis.rcItem.bottom,
                            };
                            draw_text_line(
                                hdc,
                                &row.name,
                                &mut nr,
                                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                            );
                            let _ = SelectObject(hdc, HGDIOBJ(theme.font.0));
                            SetTextColor(
                                hdc,
                                if selected {
                                    theme.text_color
                                } else {
                                    theme.muted_color
                                },
                            );
                            let mut zr = RECT {
                                left: (dis.rcItem.right - copy_w - size_w).max(nr.right),
                                top: dis.rcItem.top,
                                right: dis.rcItem.right - copy_w,
                                bottom: dis.rcItem.bottom,
                            };
                            draw_text_line(
                                hdc,
                                &row.size_text,
                                &mut zr,
                                DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                            );
                            // Copy-path glyph (also copied when the row is selected).
                            draw_received_copy_glyph(
                                hdc,
                                dis.rcItem.right - copy_w / 2,
                                (dis.rcItem.top + dis.rcItem.bottom) / 2,
                                theme.px(12),
                                theme.muted_color,
                            );
                            let _ = SelectObject(hdc, old);
                        }
                        return Some(LRESULT(1));
                    }
                    let pressed =
                        (dis.itemState.0 & windows::Win32::UI::Controls::ODS_SELECTED.0) != 0;
                    let (lbl, primary) = match dis.CtlID as i32 {
                        ID_BTN_RECV_SEND_BACK => (send_back_lbl.as_str(), true),
                        ID_BTN_RECV_OPEN_FOLDER => (open_folder_lbl.as_str(), false),
                        ID_BTN_RECV_OPEN_ITEM => (open_item_lbl.as_str(), false),
                        ID_BTN_RECV_CLOSE => (close_lbl.as_str(), false),
                        _ => return None,
                    };
                    draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        lbl,
                        primary,
                        pressed,
                        false,
                        theme.is_dark,
                        if primary { theme.bold_font } else { theme.font },
                    );
                    Some(LRESULT(1))
                }
                WM_COMMAND => {
                    let id = (wparam.0 & 0xFFFF) as i32;
                    let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                    match id {
                        ID_BTN_RECV_OPEN_FOLDER => {
                            shell_open_path(hwnd, &recv_dir_owned);
                            Some(LRESULT(0))
                        }
                        ID_BTN_RECV_SEND_BACK => {
                            // Two-way transfer: collect only top-level received files/folders so
                            // expanding a folder tree never duplicates child paths when sending back.
                            let paths: Vec<std::path::PathBuf> = tree
                                .lock()
                                .map(|t| t.top_level_paths())
                                .unwrap_or_default();
                            if let Ok(mut slot) = send_back_for_cmd.lock() {
                                *slot = Some(paths);
                            }
                            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                            Some(LRESULT(0))
                        }
                        ID_BTN_RECV_OPEN_ITEM => {
                            let idx =
                                SendMessageW(*list_hwnd_ptr, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                            if idx >= 0 {
                                let path = rows
                                    .lock()
                                    .ok()
                                    .and_then(|rows| rows.get(idx as usize).map(|r| r.path.clone()));
                                if let Some(path) = path {
                                    shell_open_path(hwnd, &path);
                                }
                            }
                            Some(LRESULT(0))
                        }
                        ID_LIST_RECV_ITEMS if code == LBN_SELCHANGE => {
                            let idx = SendMessageW(
                                *list_hwnd_ptr,
                                LB_GETCURSEL,
                                WPARAM(0),
                                LPARAM(0),
                            )
                            .0;
                            if idx >= 0 {
                                let clicked_row = rows
                                    .lock()
                                    .ok()
                                    .and_then(|rows| rows.get(idx as usize).cloned());
                                if let Some(row) = clicked_row {
                                    // Single-clicking the chevron zone on a folder row expands/collapses it.
                                    let mut pt = POINT::default();
                                    let clicked_chevron = row.expandable
                                        && GetCursorPos(&mut pt).is_ok()
                                        && ScreenToClient(*list_hwnd_ptr, &mut pt).as_bool()
                                        && pt.x >= 0
                                        && pt.x <= theme.px(36);
                                    if clicked_chevron {
                                        let toggled = tree
                                            .lock()
                                            .map(|mut t| t.toggle_node(row.node_idx))
                                            .unwrap_or(false);
                                        if toggled {
                                            let next_rows = tree
                                                .lock()
                                                .map(|t| t.visible_rows())
                                                .unwrap_or_default();
                                            let _ = SendMessageW(
                                                *list_hwnd_ptr,
                                                LB_RESETCONTENT,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                            for r in &next_rows {
                                                let w = to_wide(&r.name);
                                                let _ = SendMessageW(
                                                    *list_hwnd_ptr,
                                                    LB_ADDSTRING,
                                                    WPARAM(0),
                                                    LPARAM(w.as_ptr() as isize),
                                                );
                                            }
                                            if let Ok(mut slot) = rows.lock() {
                                                *slot = next_rows;
                                            }
                                            let _ = SendMessageW(
                                                *list_hwnd_ptr,
                                                LB_SETCURSEL,
                                                WPARAM(idx as usize),
                                                LPARAM(0),
                                            );
                                        }
                                    } else {
                                        crate::ui::main_window::copy_text_to_clipboard(
                                            hwnd,
                                            &row.path.to_string_lossy(),
                                        );
                                    }
                                }
                            }
                            Some(LRESULT(0))
                        }
                        ID_LIST_RECV_ITEMS if code == LBN_DBLCLK => {
                            let idx =
                                SendMessageW(*list_hwnd_ptr, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                            if idx >= 0 {
                                let clicked_row = rows
                                    .lock()
                                    .ok()
                                    .and_then(|rows| rows.get(idx as usize).cloned());
                                if let Some(row) = clicked_row {
                                    if row.expandable {
                                        let toggled = tree
                                            .lock()
                                            .map(|mut t| t.toggle_node(row.node_idx))
                                            .unwrap_or(false);
                                        if toggled {
                                            let next_rows = tree
                                                .lock()
                                                .map(|t| t.visible_rows())
                                                .unwrap_or_default();
                                            let _ = SendMessageW(
                                                *list_hwnd_ptr,
                                                LB_RESETCONTENT,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                            for r in &next_rows {
                                                let w = to_wide(&r.name);
                                                let _ = SendMessageW(
                                                    *list_hwnd_ptr,
                                                    LB_ADDSTRING,
                                                    WPARAM(0),
                                                    LPARAM(w.as_ptr() as isize),
                                                );
                                            }
                                            if let Ok(mut slot) = rows.lock() {
                                                *slot = next_rows;
                                            }
                                            let _ = SendMessageW(
                                                *list_hwnd_ptr,
                                                LB_SETCURSEL,
                                                WPARAM(idx as usize),
                                                LPARAM(0),
                                            );
                                        }
                                    } else {
                                        shell_open_path(hwnd, &row.path);
                                    }
                                }
                            }
                            Some(LRESULT(0))
                        }
                        ID_BTN_RECV_CLOSE => {
                            let _ = DestroyWindow(hwnd);
                            Some(LRESULT(0))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        },
    );
    send_back.lock().ok().and_then(|mut slot| slot.take())
}

#[cfg(test)]
mod tests {
    use super::{build_received_rows, compute_verified_badge_width_px, RecvTree};
    use std::path::PathBuf;

    #[test]
    fn received_tree_groups_nested_files_and_toggles_expand_collapse() {
        let root = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("tmp")
            .join(format!("recv-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Photos").join("day1")).unwrap();
        std::fs::write(root.join("Photos").join("a.jpg"), b"123456").unwrap();
        std::fs::write(root.join("Photos").join("day1").join("b.jpg"), b"12").unwrap();
        std::fs::write(root.join("readme.txt"), b"hi").unwrap();

        let items = vec![
            root.join("Photos").join("a.jpg"),
            root.join("Photos").join("day1").join("b.jpg"),
            root.join("readme.txt"),
        ];
        let mut tree = RecvTree::build(&root, &items, "Folder");
        // Multiple top-level items: folder starts collapsed.
        let collapsed = tree.visible_rows();
        assert_eq!(collapsed.len(), 2);
        assert!(collapsed[0].expandable);
        assert!(!collapsed[0].expanded);
        assert_eq!(collapsed[0].name, "Photos");
        assert_eq!(collapsed[0].size_text, "Folder (2)");
        assert_eq!(collapsed[1].name, "readme.txt");
        assert_eq!(collapsed[1].size_text, "2 B");

        // Expand folder -> reveals both nested files at depth 1.
        assert!(tree.toggle_node(0));
        let expanded = tree.visible_rows();
        assert_eq!(expanded.len(), 4);
        assert!(expanded[0].expanded);
        assert_eq!(expanded[1].depth, 1);
        assert_eq!(expanded[1].name, "a.jpg");
        assert_eq!(expanded[1].size_text, "6 B");
        assert_eq!(expanded[2].depth, 1);
        assert_eq!(expanded[2].name, "day1/b.jpg");
        assert_eq!(expanded[2].size_text, "2 B");

        // Send-back top-level paths stay deduplicated even when expanded.
        let top = tree.top_level_paths();
        assert_eq!(top, vec![root.join("Photos"), root.join("readme.txt")]);

        // Single small folder auto-expands immediately.
        let single = RecvTree::build(
            &root,
            &[
                root.join("Photos").join("a.jpg"),
                root.join("Photos").join("day1").join("b.jpg"),
            ],
            "Folder",
        );
        let single_rows = single.visible_rows();
        assert_eq!(single_rows.len(), 3);
        assert!(single_rows[0].expanded);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn received_rows_are_deduplicated_and_keep_dirs_sizes_and_missing_paths() {
        let root = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("tmp")
            .join(format!("recv-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"abcd").unwrap();

        let items = vec![
            root.join("a.txt"),
            root.join("a.txt"),
            root.join("sub"),
            root.join("missing.bin"),
        ];
        let rows = build_received_rows(&root, &items, "Folder");
        assert_eq!(rows.len(), 3, "duplicate paths collapse to one row");
        assert_eq!(rows[0].name, "a.txt");
        assert_eq!(rows[0].size_text, "4 B");
        assert!(!rows[0].is_dir);
        assert!(rows[1].is_dir);
        assert_eq!(rows[1].size_text, "Folder");
        assert_eq!(
            rows[2].size_text, "—",
            "missing files show a placeholder instead of an empty string (empty text used to crash DrawTextW)"
        );

        // No items: the receive folder itself is the single fallback row.
        let fallback = build_received_rows(&root, &[], "Folder");
        assert_eq!(fallback.len(), 1);
        assert!(fallback[0].is_dir);
        assert_eq!(fallback[0].path, root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verified_badge_width_accommodates_text_plus_padding_and_clamps() {
        // CJK / localized string at 150% DPI (~190px text) gets full width + 2*21px padding = 232px
        assert_eq!(compute_verified_badge_width_px(190, 21, 165, 420), 232);
        // Short text respects minimum pill width
        assert_eq!(compute_verified_badge_width_px(50, 14, 110, 300), 110);
        // Very long text clamps safely to header budget
        assert_eq!(compute_verified_badge_width_px(400, 14, 110, 280), 280);
    }
}