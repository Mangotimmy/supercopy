//! Fluent "What's New" (scrollable changelog), Keyboard Shortcuts (2-column Fluent keycaps),
//! and LAN Web Phone Remote (scannable QR code + PIN + URL) dialogs.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor, DT_CENTER,
    DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HDC, HGDIOBJ, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;
use crate::platform::settings::Settings;
use crate::ui::fluent_dialog::{
    apply_dark_scrollbar_theme, run_fluent_modal, FluentThemeResources,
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
    let mut w: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut w, rc, flags);
}

/// Displays the Fluent scrollable "What's New" dialog after upgrading to a new SuperCopy version.
pub fn show_whats_new_dialog(parent: HWND, is_dark: bool, dpi: u32) {
    let version = env!("CARGO_PKG_VERSION");
    let title = fill_template(tf("whats_new.title"), &[version]);
    let heading = fill_template(tf("whats_new.heading"), &[version]);
    let items: [String; 7] = [
        format!("• {}", t("whats_new.item_phone_remote")),
        format!("• {}", t("whats_new.item_animations")),
        format!("• {}", t("whats_new.item_fluent")),
        format!("• {}", t("whats_new.item_shift_select")),
        format!("• {}", t("whats_new.item_shortcuts")),
        format!("• {}", t("whats_new.item_gpu_mode")),
        format!("• {}", t("whats_new.item_installer")),
    ];
    let body = items.join("\r\n\r\n");
    let close_label = t("whats_new.close").to_string();

    let width_dip = 560;
    let height_dip = 460;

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
    let title = t("lan.remote.title").to_string();
    let hint = t("lan.remote.scan_hint").to_string();
    let pin_text = format!("{}: {}", t("lan.remote.pin_label"), pin);
    let url_owned = url_with_pin.to_string();
    let copy_label = t("lan.remote.copy_url").to_string();
    let copied_label = t("lan.remote.copied").to_string();
    let stop_label = t("lan.remote.stop").to_string();
    let close_label = t("job.close").to_string();
    let (qr_n, qr_grid) = generate_qr_v3(url_with_pin.as_bytes());
    let mut stop_requested = false;
    let mut copied_state = false;
    let stop_ptr: *mut bool = &mut stop_requested;
    let copied_ptr: *mut bool = &mut copied_state;
    let mut copy_btn_hwnd = HWND::default();
    let copy_btn_ptr: *mut HWND = &mut copy_btn_hwnd;

    let width_dip = 460;
    let height_dip = 510;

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

                // Top instruction heading.
                SetBkMode(hdc, TRANSPARENT);
                let old_font = SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                SetTextColor(hdc, theme.text_color);
                let mut hint_rc = RECT {
                    left: theme.px(20),
                    top: theme.px(16),
                    right: rc.right - theme.px(20),
                    bottom: theme.px(44),
                };
                draw_text_line(hdc, &hint, &mut hint_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

                // Crisp white quiet-zone card + QR modules centered.
                let cell = theme.px(8).max(4);
                let quiet = cell * 2;
                let qr_px = qr_n as i32 * cell;
                let box_w = qr_px + quiet * 2;
                let bx = (rc.right - box_w) / 2;
                let by = theme.px(54);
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
                draw_text_line(hdc, &pin_text, &mut pin_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

                SelectObject(hdc, HGDIOBJ(theme.font.0));
                SetTextColor(hdc, theme.muted_color);
                let mut url_rc = RECT {
                    left: theme.px(16),
                    top: info_top + theme.px(26),
                    right: rc.right - theme.px(16),
                    bottom: info_top + theme.px(52),
                };
                draw_text_line(hdc, &url_owned, &mut url_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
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

/// Shows a Fluent dark/light modal listing all received P2P files and folders on the target PC.
pub fn show_p2p_received_dialog(
    parent: HWND,
    receive_dir: &std::path::Path,
    items: &[std::path::PathBuf],
    verified: bool,
    is_dark: bool,
    dpi: u32,
) {
    let title = t("lan.received_dialog.title").to_string();
    let subtitle = fill_template(
        t("lan.received_dialog.subtitle"),
        &[&receive_dir.to_string_lossy()],
    );
    let open_folder_lbl = t("lan.received_dialog.open_folder").to_string();
    let open_item_lbl = t("lan.received_dialog.open_item").to_string();
    let close_lbl = t("lan.received_dialog.close").to_string();
    let verified_lbl = t("lan.received_dialog.verified").to_string();

    // Build deduplicated display entries; if items list is empty, fall back to receive_dir contents.
    let mut rows: Vec<(std::path::PathBuf, String, String, bool)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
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
        let meta = std::fs::metadata(&full).ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size_txt = if is_dir {
            "Folder".to_string()
        } else {
            meta.map(|m| format_recv_size(m.len())).unwrap_or_default()
        };
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| full.to_string_lossy().into_owned());
        rows.push((full, name, size_txt, is_dir));
    }
    if rows.is_empty() {
        rows.push((
            receive_dir.to_path_buf(),
            receive_dir.to_string_lossy().into_owned(),
            "Folder".to_string(),
            true,
        ));
    }

    let recv_dir_owned = receive_dir.to_path_buf();
    let rows_ptr = &rows as *const Vec<(std::path::PathBuf, String, String, bool)>;
    let mut list_hwnd = HWND::default();
    let list_hwnd_ptr = &mut list_hwnd as *mut HWND;

    let width_dip = 560;
    let height_dip = 420;

    run_fluent_modal(
        parent,
        &title,
        width_dip,
        height_dip,
        is_dark,
        dpi,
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
                theme.px(24),
                theme.px(78),
                theme.px(width_dip - 48),
                theme.px(height_dip - 150),
                Some(&hwnd),
                Some(&HMENU(ID_LIST_RECV_ITEMS as usize as *mut _)),
                inst,
                None,
            ) {
                *list_hwnd_ptr = lb;
                apply_dark_scrollbar_theme(lb, theme.is_dark);
                let _ = SendMessageW(lb, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                for (_, name, _, _) in &*rows_ptr {
                    let w = to_wide(name);
                    let _ = SendMessageW(lb, LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
                }
                let _ = SendMessageW(lb, LB_SETCURSEL, WPARAM(0), LPARAM(0));
            }

            let btn_y = theme.px(height_dip - 54);
            let btn_h = theme.px(34);
            let btn_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32));
            let open_folder_w = to_wide(&open_folder_lbl);
            let open_item_w = to_wide(&open_item_lbl);
            let close_w = to_wide(&close_lbl);

            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(open_folder_w.as_ptr()),
                btn_style,
                theme.px(24),
                btn_y,
                theme.px(150),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_OPEN_FOLDER as usize as *mut _)),
                inst,
                None,
            );
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(open_item_w.as_ptr()),
                btn_style,
                theme.px(184),
                btn_y,
                theme.px(136),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_OPEN_ITEM as usize as *mut _)),
                inst,
                None,
            );
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cls_btn.as_ptr()),
                PCWSTR::from_raw(close_w.as_ptr()),
                btn_style,
                theme.px(width_dip - 124),
                btn_y,
                theme.px(100),
                btn_h,
                Some(&hwnd),
                Some(&HMENU(ID_BTN_RECV_CLOSE as usize as *mut _)),
                inst,
                None,
            );
        },
        |hwnd, msg, wparam, lparam, theme| unsafe {
            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, theme.canvas_brush);
                    SetBkMode(hdc, TRANSPARENT);

                    let old = SelectObject(hdc, HGDIOBJ(theme.bold_font.0));
                    SetTextColor(hdc, theme.text_color);
                    let mut tr = RECT {
                        left: theme.px(24),
                        top: theme.px(16),
                        right: rc.right - theme.px(160),
                        bottom: theme.px(44),
                    };
                    draw_text_line(hdc, &title, &mut tr, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

                    if verified {
                        let ok_col = if theme.is_dark { COLORREF(0x005FCB6C) } else { COLORREF(0x00107C10) };
                        let badge_rc = RECT {
                            left: rc.right - theme.px(154),
                            top: theme.px(18),
                            right: rc.right - theme.px(24),
                            bottom: theme.px(42),
                        };
                        let pen = CreatePen(PS_SOLID, 1, ok_col);
                        let op = SelectObject(hdc, HGDIOBJ(pen.0));
                        let ob = SelectObject(hdc, HGDIOBJ(theme.surface_brush.0));
                        let _ = RoundRect(hdc, badge_rc.left, badge_rc.top, badge_rc.right, badge_rc.bottom, theme.px(6), theme.px(6));
                        let _ = SelectObject(hdc, op);
                        let _ = SelectObject(hdc, ob);
                        let _ = DeleteObject(HGDIOBJ(pen.0));
                        SetTextColor(hdc, ok_col);
                        let mut btr = badge_rc;
                        draw_text_line(hdc, &verified_lbl, &mut btr, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
                    }

                    let _ = SelectObject(hdc, HGDIOBJ(theme.font.0));
                    SetTextColor(hdc, theme.muted_color);
                    let mut sr = RECT {
                        left: theme.px(24),
                        top: theme.px(46),
                        right: rc.right - theme.px(24),
                        bottom: theme.px(70),
                    };
                    draw_text_line(hdc, &subtitle, &mut sr, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
                    let _ = SelectObject(hdc, old);
                    let _ = EndPaint(hwnd, &ps);
                    Some(LRESULT(0))
                }
                WM_MEASUREITEM => {
                    let mis = &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                    mis.itemHeight = theme.px(32) as u32;
                    Some(LRESULT(1))
                }
                WM_CTLCOLORLISTBOX => {
                    let hdc = HDC(wparam.0 as *mut _);
                    SetBkColor(hdc, theme.surface_color);
                    SetTextColor(hdc, theme.text_color);
                    Some(LRESULT(theme.surface_brush.0 as isize))
                }
                WM_DRAWITEM => {
                    let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    if dis.CtlID == ID_LIST_RECV_ITEMS as u32 {
                        let hdc = dis.hDC;
                        let selected = (dis.itemState.0 & windows::Win32::UI::Controls::ODS_SELECTED.0) != 0;
                        FillRect(hdc, &dis.rcItem, theme.surface_brush);
                        if selected {
                            let pill = RECT {
                                left: dis.rcItem.left + theme.px(4),
                                top: dis.rcItem.top + theme.px(2),
                                right: dis.rcItem.right - theme.px(4),
                                bottom: dis.rcItem.bottom - theme.px(2),
                            };
                            let pen = CreatePen(PS_SOLID, 1, theme.accent_color);
                            let op = SelectObject(hdc, HGDIOBJ(pen.0));
                            let ob = SelectObject(hdc, HGDIOBJ(theme.accent_brush.0));
                            let _ = RoundRect(hdc, pill.left, pill.top, pill.right, pill.bottom, theme.px(6), theme.px(6));
                            let _ = SelectObject(hdc, op);
                            let _ = SelectObject(hdc, ob);
                            let _ = DeleteObject(HGDIOBJ(pen.0));
                        }
                        if let Some((_, name, size_txt, is_dir)) = (&*rows_ptr).get(dis.itemID as usize) {
                            let prefix = if *is_dir { "📁  " } else { "📄  " };
                            let label = format!("{prefix}{name}");
                            SetBkMode(hdc, TRANSPARENT);
                            let old = SelectObject(hdc, HGDIOBJ(theme.font.0));
                            SetTextColor(
                                hdc,
                                if selected {
                                    COLORREF(0x00FFFFFF)
                                } else {
                                    theme.text_color
                                },
                            );
                            let mut nr = RECT {
                                left: dis.rcItem.left + theme.px(12),
                                top: dis.rcItem.top,
                                right: dis.rcItem.right - theme.px(96),
                                bottom: dis.rcItem.bottom,
                            };
                            draw_text_line(hdc, &label, &mut nr, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
                            SetTextColor(
                                hdc,
                                if selected {
                                    COLORREF(0x00FFFFFF)
                                } else {
                                    theme.muted_color
                                },
                            );
                            let mut zr = RECT {
                                left: dis.rcItem.right - theme.px(92),
                                top: dis.rcItem.top,
                                right: dis.rcItem.right - theme.px(12),
                                bottom: dis.rcItem.bottom,
                            };
                            draw_text_line(hdc, size_txt, &mut zr, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
                            let _ = SelectObject(hdc, old);
                        }
                        return Some(LRESULT(1));
                    }
                    let pressed = (dis.itemState.0 & windows::Win32::UI::Controls::ODS_SELECTED.0) != 0;
                    let (lbl, primary) = match dis.CtlID as i32 {
                        ID_BTN_RECV_OPEN_FOLDER => (open_folder_lbl.as_str(), true),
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
                        ID_BTN_RECV_OPEN_ITEM => {
                            let idx = SendMessageW(*list_hwnd_ptr, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                            if idx >= 0 {
                                if let Some((path, _, _, _)) = (&*rows_ptr).get(idx as usize) {
                                    shell_open_path(hwnd, path);
                                }
                            }
                            Some(LRESULT(0))
                        }
                        ID_LIST_RECV_ITEMS if code == LBN_DBLCLK => {
                            let idx = SendMessageW(*list_hwnd_ptr, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                            if idx >= 0 {
                                if let Some((path, _, _, _)) = (&*rows_ptr).get(idx as usize) {
                                    shell_open_path(hwnd, path);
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
}
