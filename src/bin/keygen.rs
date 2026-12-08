#![windows_subsystem = "windows"]

//! SuperCopy Pro - Standalone Machine-ID Key Generator.
//!
//! Generates cryptographically signed, randomized offline license keys locked to a target Machine ID.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, GlobalFree, HGLOBAL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, SetBkColor,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT,
    HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, DRAWITEMSTRUCT, ICC_STANDARD_CLASSES, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use supercopy::core::path_utils::to_wide;
use supercopy::platform::license::{
    generate_license_key, get_machine_id, normalize_machine_id, verify_license_key,
    TIER_ENTERPRISE, TIER_PRO_PERPETUAL,
};
use supercopy::platform::settings::Settings;
use supercopy::ui::i18n::{current_language, detect_system_language, set_current_language, t, Language};
use supercopy::ui::main_window::query_window_dpi;
use supercopy::ui::theme::draw_fluent_button;

const ID_MACHINE_ID_EDIT: i32 = 5001;
const ID_BTN_PASTE: i32 = 5002;
const ID_BTN_THIS_PC: i32 = 5003;
const ID_TIER_COMBO: i32 = 5004;
const ID_BTN_GENERATE: i32 = 5005;
const ID_RESULT_EDIT: i32 = 5006;
const ID_BTN_COPY_KEY: i32 = 5007;
const ID_STATUS_LABEL: i32 = 5008;
const ID_LANG_COMBO: i32 = 5009;
const ID_TIP_BOX: i32 = 5010;

#[inline]
fn px(dip: f32, dpi: u32) -> i32 {
    ((dip * dpi as f32) / 96.0).round() as i32
}

#[derive(Clone, PartialEq, Eq)]
enum StatusKind {
    Ready,
    Pasted,
    LoadedLocal,
    Copied,
    GeneratedOk(String),
    ErrInvalidId,
}

#[allow(dead_code)]
struct KeygenState {
    hwnd: HWND,
    dpi: u32,
    is_dark: bool,
    hdr_label: HWND,
    sub_label: HWND,
    lang_label: HWND,
    lang_combo: HWND,
    target_id_label: HWND,
    machine_id_edit: HWND,
    btn_paste: HWND,
    btn_this_pc: HWND,
    edition_label: HWND,
    tier_combo: HWND,
    btn_generate: HWND,
    generated_key_label: HWND,
    result_edit: HWND,
    btn_copy_key: HWND,
    status_label: HWND,
    tip_box: HWND,
    status_kind: StatusKind,
    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    sunken_brush: HBRUSH,
    font: HFONT,
    bold_font: HFONT,
    canvas_color: COLORREF,
    surface_color: COLORREF,
    sunken_color: COLORREF,
    text_primary: COLORREF,
    text_secondary: COLORREF,
    accent_color: COLORREF,
}

fn create_gdi_font(dpi: u32, size_pt: i32, weight: i32) -> HFONT {
    let wide = to_wide("Segoe UI");
    let height = -(size_pt * dpi as i32 / 72);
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
            PCWSTR::from_raw(wide.as_ptr()),
        )
    }
}

fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let wide = to_wide(text);
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(hwnd).is_ok() {
            let _ = EmptyClipboard();
            let h_mem = GlobalAlloc(GHND, byte_len);
            if let Ok(h_mem) = h_mem {
                let ptr = GlobalLock(h_mem);
                let mut handed_to_clipboard = false;
                if !ptr.is_null() {
                    core::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
                    let _ = GlobalUnlock(h_mem);
                    handed_to_clipboard = SetClipboardData(
                        13, /* CF_UNICODETEXT */
                        windows::Win32::Foundation::HANDLE(h_mem.0),
                    )
                    .is_ok();
                }
                if !handed_to_clipboard {
                    let _ = GlobalFree(h_mem);
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn read_from_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(13).is_ok() && OpenClipboard(hwnd).is_ok() {
            let handle = GetClipboardData(13);
            let mut text = None;
            if let Ok(handle) = handle {
                let h_glob = HGLOBAL(handle.0);
                let ptr = GlobalLock(h_glob);
                if !ptr.is_null() {
                    let pw = PCWSTR::from_raw(ptr as *const u16);
                    if let Ok(s) = pw.to_string() {
                        text = Some(s);
                    }
                    let _ = GlobalUnlock(h_glob);
                }
            }
            let _ = CloseClipboard();
            return text;
        }
    }
    None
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

fn main() {
    // Release the thread-local D2D control cache before process exit (TLS-destructor DXGI fault).
    let _d2d_state_guard = supercopy::ui::dark_controls::ThreadD2dStateGuard;
    supercopy::ui::ffi_safety::install_standalone_panic_hook("keygen");
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        // CLI Mode
        let mut target_id = String::new();
        let mut tier = TIER_PRO_PERPETUAL;
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--machine-id" | "-m" => {
                    if i + 1 < args.len() {
                        target_id = args[i + 1].clone();
                        i += 1;
                    }
                }
                "--enterprise" | "-e" => {
                    tier = TIER_ENTERPRISE;
                }
                "--help" | "-h" => {
                    println!("SuperCopy KeyGen (CLI Mode)");
                    println!("Usage: SuperCopyKeyGen.exe --machine-id <SC-XXXX-XXXX-XXXX-XXXX> [--enterprise]");
                    return;
                }
                _ => {}
            }
            i += 1;
        }

        if target_id.is_empty() {
            target_id = get_machine_id();
        }

        match generate_license_key(&target_id, tier) {
            Ok(key) => {
                println!("Machine ID: {}", normalize_machine_id(&target_id));
                println!("Generated License Key: {}", key);
                let _ = verify_license_key(&key, &target_id);
            }
            Err(e) => {
                eprintln!("Error: {}", e);
            }
        }
        return;
    }

    // GUI Mode
    run_gui();
}

fn resolve_initial_language() -> Language {
    if let Ok(settings) = Settings::load() {
        if !settings.language.trim().is_empty() {
            return Language::from_code(&settings.language);
        }
    }
    detect_system_language()
}

fn run_gui() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: core::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    }

    let initial_lang = resolve_initial_language();
    set_current_language(initial_lang);

    let dpi = 96;
    let is_dark = supercopy::ui::main_window::is_system_dark_mode();

    let canvas_color = if is_dark { COLORREF(0x00202020) } else { COLORREF(0x00F3F3F3) };
    let surface_color = if is_dark { COLORREF(0x002D2D2D) } else { COLORREF(0x00FFFFFF) };
    let sunken_color = if is_dark { COLORREF(0x00181818) } else { COLORREF(0x00FFFFFF) };
    let text_primary = if is_dark { COLORREF(0x00FFFFFF) } else { COLORREF(0x001B1B1B) };
    let text_secondary = if is_dark { COLORREF(0x00A0A0A0) } else { COLORREF(0x005C5C5C) };
    let accent_color = COLORREF(0x00BD6C0F); // #0F6CBD in Win32 BGR

    let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
    let surface_brush = unsafe { CreateSolidBrush(surface_color) };
    let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };
    let font = create_gdi_font(dpi, 10, FW_NORMAL.0 as i32);
    let bold_font = create_gdi_font(dpi, 11, FW_SEMIBOLD.0 as i32);

    let state = Box::new(KeygenState {
        hwnd: HWND::default(),
        dpi,
        is_dark,
        hdr_label: HWND::default(),
        sub_label: HWND::default(),
        lang_label: HWND::default(),
        lang_combo: HWND::default(),
        target_id_label: HWND::default(),
        machine_id_edit: HWND::default(),
        btn_paste: HWND::default(),
        btn_this_pc: HWND::default(),
        edition_label: HWND::default(),
        tier_combo: HWND::default(),
        btn_generate: HWND::default(),
        generated_key_label: HWND::default(),
        result_edit: HWND::default(),
        btn_copy_key: HWND::default(),
        status_label: HWND::default(),
        tip_box: HWND::default(),
        status_kind: StatusKind::Ready,
        canvas_brush,
        surface_brush,
        sunken_brush,
        font,
        bold_font,
        canvas_color,
        surface_color,
        sunken_color,
        text_primary,
        text_secondary,
        accent_color,
    });

    let state_ptr = Box::into_raw(state);

    unsafe {
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
            .unwrap_or_default();
        let class_name = to_wide("SuperCopyKeyGenWindowClass");

        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
            lpfnWndProc: Some(keygen_wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: canvas_brush,
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let init_width = 680;
        let init_height = 520;
        let left = (GetSystemMetrics(SM_CXSCREEN) - init_width) / 2;
        let top = (GetSystemMetrics(SM_CYSCREEN) - init_height) / 2;

        let title = to_wide(t("keygen.title"));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            left,
            top,
            init_width,
            init_height,
            None::<&HWND>,
            None,
            instance,
            Some(state_ptr as *const core::ffi::c_void),
        );

        if let Ok(hwnd) = hwnd {
            let state_ref = &mut *state_ptr;
            state_ref.hwnd = hwnd;
            supercopy::ui::main_window::update_window_dark_mode(hwnd, is_dark);

            // Query actual monitor DPI and rescale fonts + window size
            let actual_dpi = query_window_dpi(hwnd);
            state_ref.dpi = actual_dpi;
            let _ = DeleteObject(HGDIOBJ(state_ref.font.0));
            let _ = DeleteObject(HGDIOBJ(state_ref.bold_font.0));
            state_ref.font = create_gdi_font(actual_dpi, 10, FW_NORMAL.0 as i32);
            state_ref.bold_font = create_gdi_font(actual_dpi, 11, FW_SEMIBOLD.0 as i32);

            let scaled_w = px(680.0, actual_dpi);
            let scaled_h = px(520.0, actual_dpi);
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let scaled_left = ((screen_w - scaled_w) / 2).max(0);
            let scaled_top = ((screen_h - scaled_h) / 2).max(0);

            init_controls(state_ref);
            update_ui_strings(state_ref);

            let _ = SetWindowPos(
                hwnd,
                None,
                scaled_left,
                scaled_top,
                scaled_w,
                scaled_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );

            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            reposition_controls(state_ref, client.right - client.left, client.bottom - client.top);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if !IsDialogMessageW(hwnd, &msg).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        } else {
            // CreateWindowExW failed before WM_NCDESTROY could run: reclaim state and GDI handles.
            let state = Box::from_raw(state_ptr);
            let _ = DeleteObject(HGDIOBJ(state.canvas_brush.0));
            let _ = DeleteObject(HGDIOBJ(state.surface_brush.0));
            let _ = DeleteObject(HGDIOBJ(state.sunken_brush.0));
            let _ = DeleteObject(HGDIOBJ(state.font.0));
            let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
        }
    }
}

unsafe fn apply_fonts(state: &KeygenState) {
    let normal_ctrls = [
        state.sub_label,
        state.lang_label,
        state.lang_combo,
        state.target_id_label,
        state.machine_id_edit,
        state.btn_paste,
        state.btn_this_pc,
        state.edition_label,
        state.tier_combo,
        state.generated_key_label,
        state.result_edit,
        state.btn_copy_key,
        state.tip_box,
    ];
    for ctrl in normal_ctrls {
        if !ctrl.is_invalid() {
            let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(state.font.0 as usize), LPARAM(1));
        }
    }
    let bold_ctrls = [state.hdr_label, state.btn_generate, state.status_label];
    for ctrl in bold_ctrls {
        if !ctrl.is_invalid() {
            let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(state.bold_font.0 as usize), LPARAM(1));
        }
    }
}

unsafe fn format_status_text(kind: &StatusKind) -> String {
    match kind {
        StatusKind::Ready => t("keygen.ready").to_string(),
        StatusKind::Pasted => t("keygen.pasted").to_string(),
        StatusKind::LoadedLocal => t("keygen.loaded_local").to_string(),
        StatusKind::Copied => t("keygen.copied").to_string(),
        StatusKind::GeneratedOk(norm_id) => format!("{} ({})", t("keygen.generated_ok"), norm_id),
        StatusKind::ErrInvalidId => t("keygen.err_invalid_id").to_string(),
    }
}

unsafe fn update_ui_strings(state: &mut KeygenState) {
    set_text(state.hwnd, t("keygen.title"));
    set_text(state.hdr_label, t("keygen.header"));
    set_text(state.sub_label, t("keygen.subtitle"));
    set_text(state.lang_label, t("keygen.language"));
    set_text(state.target_id_label, t("keygen.target_id"));
    set_text(state.btn_paste, t("keygen.paste"));
    set_text(state.btn_this_pc, t("keygen.this_pc"));
    set_text(state.edition_label, t("keygen.edition"));
    set_text(state.btn_generate, t("keygen.generate"));
    set_text(state.generated_key_label, t("keygen.generated_key"));
    set_text(state.btn_copy_key, t("keygen.copy_key"));

    // Preserve tier combo selection while updating item labels
    let prev_sel = SendMessageW(state.tier_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    let sel_idx = if prev_sel < 0 { 0 } else { prev_sel as usize };
    let _ = SendMessageW(state.tier_combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
    let opt1 = to_wide(t("keygen.tier_pro"));
    let opt2 = to_wide(t("keygen.tier_enterprise"));
    let _ = SendMessageW(state.tier_combo, CB_ADDSTRING, WPARAM(0), LPARAM(opt1.as_ptr() as isize));
    let _ = SendMessageW(state.tier_combo, CB_ADDSTRING, WPARAM(0), LPARAM(opt2.as_ptr() as isize));
    let _ = SendMessageW(state.tier_combo, CB_SETCURSEL, WPARAM(sel_idx), LPARAM(0));

    let status_msg = format_status_text(&state.status_kind);
    set_text(state.status_label, &status_msg);

    let tip_text = t("keygen.tip_box").replace('\n', "\r\n");
    set_text(state.tip_box, &tip_text);

    let _ = InvalidateRect(state.hwnd, None, true);
}

unsafe fn reposition_controls(state: &mut KeygenState, width_px: i32, height_px: i32) {
    if width_px <= 0 || height_px <= 0 {
        return;
    }
    let dpi = state.dpi;
    let margin = px(24.0, dpi);
    let gap = px(8.0, dpi);
    let content_w = (width_px - margin * 2).max(px(320.0, dpi));

    let move_ctrl = |ctrl: HWND, x: i32, y: i32, w: i32, h: i32| {
        if !ctrl.is_invalid() {
            let _ = SetWindowPos(
                ctrl,
                None,
                x,
                y,
                w.max(10),
                h.max(10),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    };

    // Row 1: Header & Subtitle on left, Language label + dropdown on right
    let lang_combo_w = px(150.0, dpi);
    let lang_label_w = px(90.0, dpi);
    let lang_combo_x = width_px - margin - lang_combo_w;
    let lang_label_x = lang_combo_x - gap - lang_label_w;
    let hdr_w = (lang_label_x - margin - gap).max(px(180.0, dpi));

    let y_hdr = px(16.0, dpi);
    move_ctrl(state.hdr_label, margin, y_hdr, hdr_w, px(24.0, dpi));
    move_ctrl(state.lang_label, lang_label_x, y_hdr + px(4.0, dpi), lang_label_w, px(22.0, dpi));
    move_ctrl(state.lang_combo, lang_combo_x, y_hdr, lang_combo_w, px(180.0, dpi));

    let y_sub = px(44.0, dpi);
    move_ctrl(state.sub_label, margin, y_sub, content_w, px(22.0, dpi));

    // Row 2: Target Machine ID label + edit + Paste + This PC
    let y_target_lbl = px(76.0, dpi);
    move_ctrl(state.target_id_label, margin, y_target_lbl, content_w, px(20.0, dpi));

    let y_target_row = px(100.0, dpi);
    let row_h = px(30.0, dpi);
    let btn_this_pc_w = px(96.0, dpi);
    let btn_paste_w = px(88.0, dpi);
    let btn_this_pc_x = width_px - margin - btn_this_pc_w;
    let btn_paste_x = btn_this_pc_x - gap - btn_paste_w;
    let machine_edit_w = (btn_paste_x - gap - margin).max(px(140.0, dpi));

    move_ctrl(state.machine_id_edit, margin, y_target_row, machine_edit_w, row_h);
    move_ctrl(state.btn_paste, btn_paste_x, y_target_row, btn_paste_w, row_h);
    move_ctrl(state.btn_this_pc, btn_this_pc_x, y_target_row, btn_this_pc_w, row_h);

    // Row 3: Edition label + Tier dropdown + Generate button
    let y_edition_lbl = px(142.0, dpi);
    move_ctrl(state.edition_label, margin, y_edition_lbl, content_w, px(20.0, dpi));

    let y_edition_row = px(166.0, dpi);
    let gen_row_h = px(34.0, dpi);
    let tier_w = ((content_w as f32 * 0.42) as i32).clamp(px(200.0, dpi), px(320.0, dpi));
    let gen_btn_x = margin + tier_w + gap * 2;
    let gen_btn_w = (width_px - margin - gen_btn_x).max(px(180.0, dpi));

    move_ctrl(state.tier_combo, margin, y_edition_row + px(2.0, dpi), tier_w, px(160.0, dpi));
    move_ctrl(state.btn_generate, gen_btn_x, y_edition_row, gen_btn_w, gen_row_h);

    // Row 4: Generated License Key label + readonly edit + Copy Key button
    let y_res_lbl = px(214.0, dpi);
    move_ctrl(state.generated_key_label, margin, y_res_lbl, content_w, px(20.0, dpi));

    let y_res_row = px(238.0, dpi);
    let copy_btn_w = px(128.0, dpi);
    let copy_btn_x = width_px - margin - copy_btn_w;
    let res_edit_w = (copy_btn_x - gap - margin).max(px(160.0, dpi));

    move_ctrl(state.result_edit, margin, y_res_row, res_edit_w, row_h);
    move_ctrl(state.btn_copy_key, copy_btn_x, y_res_row, copy_btn_w, row_h);

    // Row 5: Status label
    let y_status = px(280.0, dpi);
    let status_h = px(40.0, dpi);
    move_ctrl(state.status_label, margin, y_status, content_w, status_h);

    // Row 6: Usage guide / Tip box expanding with remaining height
    let y_tip = px(326.0, dpi);
    let tip_h = (height_px - y_tip - margin).max(px(72.0, dpi));
    move_ctrl(state.tip_box, margin, y_tip, content_w, tip_h);

    let _ = InvalidateRect(state.hwnd, None, true);
}

unsafe fn init_controls(state: &mut KeygenState) {
    let hwnd = state.hwnd;
    let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
        .unwrap_or_default();

    let create_ctrl = |cls: &str, txt: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| -> HWND {
        let c_cls = to_wide(cls);
        let c_txt = to_wide(txt);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(c_cls.as_ptr()),
            PCWSTR::from_raw(c_txt.as_ptr()),
            WINDOW_STYLE(style | WS_CHILD.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            Some(&hwnd),
            Some(&HMENU(id as usize as *mut core::ffi::c_void)),
            inst,
            None,
        )
        .unwrap_or_default()
    };

    // Header Title, Subtitle & Language Selector
    state.hdr_label = create_ctrl("STATIC", "", 0, 24, 16, 400, 24, 0);
    state.sub_label = create_ctrl("STATIC", "", 0, 24, 42, 580, 20, 0);
    state.lang_label = create_ctrl("STATIC", "", 0x00000002 /* SS_RIGHT */, 430, 18, 80, 20, 0);
    state.lang_combo = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
        516,
        16,
        140,
        200,
        ID_LANG_COMBO,
    );

    let cur_lang = current_language();
    let mut cur_lang_idx = 0usize;
    for (idx, lang) in Language::ALL.iter().enumerate() {
        let label = to_wide(lang.display_name());
        let _ = SendMessageW(state.lang_combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        if *lang == cur_lang {
            cur_lang_idx = idx;
        }
    }
    let _ = SendMessageW(state.lang_combo, CB_SETCURSEL, WPARAM(cur_lang_idx), LPARAM(0));

    // Machine ID Section
    state.target_id_label = create_ctrl("STATIC", "", 0, 24, 76, 580, 20, 0);
    let local_id = get_machine_id();
    state.machine_id_edit = create_ctrl(
        "EDIT",
        &local_id,
        WS_BORDER.0 | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0,
        24,
        98,
        410,
        28,
        ID_MACHINE_ID_EDIT,
    );
    state.btn_paste = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 444, 98, 76, 28, ID_BTN_PASTE);
    state.btn_this_pc = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 528, 98, 80, 28, ID_BTN_THIS_PC);

    // Tier Dropdown & Generate Button
    state.edition_label = create_ctrl("STATIC", "", 0, 24, 142, 160, 20, 0);
    state.tier_combo = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
        24,
        164,
        240,
        140,
        ID_TIER_COMBO,
    );
    state.btn_generate = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 280, 162, 328, 34, ID_BTN_GENERATE);

    // Result License Key Section
    state.generated_key_label = create_ctrl("STATIC", "", 0, 24, 214, 380, 20, 0);
    state.result_edit = create_ctrl(
        "EDIT",
        "",
        WS_BORDER.0 | (ES_READONLY as u32) | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0,
        24,
        238,
        450,
        30,
        ID_RESULT_EDIT,
    );
    state.btn_copy_key = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 484, 238, 124, 30, ID_BTN_COPY_KEY);

    // Status Notification Label
    state.status_label = create_ctrl("STATIC", "", 0, 24, 280, 584, 40, ID_STATUS_LABEL);

    // Bottom Usage Guide / Tip Box
    state.tip_box = create_ctrl(
        "EDIT",
        "",
        WS_BORDER.0 | (ES_MULTILINE as u32) | (ES_READONLY as u32) | WS_VSCROLL.0,
        24,
        326,
        584,
        110,
        ID_TIP_BOX,
    );

    apply_fonts(state);
}

unsafe extern "system" fn keygen_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    supercopy::ui::ffi_safety::ffi_guard("keygen::keygen_wnd_proc", LRESULT(0), || {
        keygen_wnd_proc_inner(hwnd, msg, wparam, lparam)
    })
}

unsafe fn keygen_wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let state_ptr = cs.lpCreateParams as *mut KeygenState;
            supercopy::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, state_ptr as isize);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            let dpi = if !state_ptr.is_null() {
                (*state_ptr).dpi
            } else {
                query_window_dpi(hwnd)
            };
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = px(600.0, dpi);
            mmi.ptMinTrackSize.y = px(460.0, dpi);
            LRESULT(0)
        }
        WM_SIZE => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let width_px = (lparam.0 & 0xFFFF) as i16 as i32;
                let height_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                reposition_controls(state, width_px, height_px);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let new_dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if new_dpi > 0 && new_dpi != state.dpi {
                    state.dpi = new_dpi;
                    let _ = DeleteObject(HGDIOBJ(state.font.0));
                    let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
                    state.font = create_gdi_font(new_dpi, 10, FW_NORMAL.0 as i32);
                    state.bold_font = create_gdi_font(new_dpi, 11, FW_SEMIBOLD.0 as i32);
                    apply_fonts(state);
                }
                if lparam.0 != 0 {
                    let suggested = &*(lparam.0 as *const RECT);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                reposition_controls(state, client.right - client.left, client.bottom - client.top);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                FillRect(
                    HDC(wparam.0 as *mut core::ffi::c_void),
                    &client,
                    state.canvas_brush,
                );
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                let (txt, accent) = match dis.CtlID as i32 {
                    ID_BTN_GENERATE => (t("keygen.generate"), true),
                    ID_BTN_PASTE => (t("keygen.paste"), false),
                    ID_BTN_THIS_PC => (t("keygen.this_pc"), false),
                    ID_BTN_COPY_KEY => (t("keygen.copy_key"), false),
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
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let child = HWND(lparam.0 as *mut core::ffi::c_void);
                if child == state.result_edit {
                    SetBkColor(dc, state.sunken_color);
                    SetTextColor(dc, state.text_primary);
                    return LRESULT(state.sunken_brush.0 as isize);
                }
                if child == state.tip_box {
                    SetBkColor(dc, state.surface_color);
                    SetTextColor(dc, state.text_secondary);
                    return LRESULT(state.surface_brush.0 as isize);
                }
                SetBkMode(dc, TRANSPARENT);
                SetBkColor(dc, state.canvas_color);
                if child == state.status_label {
                    SetTextColor(dc, state.accent_color);
                } else if child == state.sub_label {
                    SetTextColor(dc, state.text_secondary);
                } else {
                    SetTextColor(dc, state.text_primary);
                }
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let child = HWND(lparam.0 as *mut core::ffi::c_void);
                if child == state.tip_box {
                    SetBkColor(dc, state.surface_color);
                    SetTextColor(dc, state.text_secondary);
                    return LRESULT(state.surface_brush.0 as isize);
                }
                SetBkColor(dc, state.sunken_color);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.sunken_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetBkMode(dc, TRANSPARENT);
                SetBkColor(dc, state.canvas_color);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if state_ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let state = &mut *state_ptr;
            let id = (wparam.0 & 0xFFFF) as i32;
            let notif = ((wparam.0 >> 16) & 0xFFFF) as u32;

            match id {
                ID_LANG_COMBO => {
                    if notif == CBN_SELCHANGE {
                        let sel = SendMessageW(state.lang_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                        if sel >= 0 && (sel as usize) < Language::ALL.len() {
                            let lang = Language::ALL[sel as usize];
                            set_current_language(lang);
                            update_ui_strings(state);
                        }
                    }
                }
                ID_BTN_PASTE => {
                    if let Some(text) = read_from_clipboard(hwnd) {
                        set_text(state.machine_id_edit, text.trim());
                        state.status_kind = StatusKind::Pasted;
                        let msg = format_status_text(&state.status_kind);
                        set_text(state.status_label, &msg);
                    }
                }
                ID_BTN_THIS_PC => {
                    let local_id = get_machine_id();
                    set_text(state.machine_id_edit, &local_id);
                    state.status_kind = StatusKind::LoadedLocal;
                    let msg = format_status_text(&state.status_kind);
                    set_text(state.status_label, &msg);
                }
                ID_BTN_GENERATE => {
                    let input_id = get_text(state.machine_id_edit).trim().to_string();
                    if input_id.is_empty() {
                        state.status_kind = StatusKind::ErrInvalidId;
                        let msg = format_status_text(&state.status_kind);
                        set_text(state.status_label, &msg);
                        return LRESULT(0);
                    }
                    let sel = SendMessageW(state.tier_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    let tier = if sel == 1 { TIER_ENTERPRISE } else { TIER_PRO_PERPETUAL };

                    match generate_license_key(&input_id, tier) {
                        Ok(key) => {
                            set_text(state.result_edit, &key);
                            state.status_kind = StatusKind::GeneratedOk(normalize_machine_id(&input_id));
                            let msg = format_status_text(&state.status_kind);
                            set_text(state.status_label, &msg);
                        }
                        Err(_) => {
                            state.status_kind = StatusKind::ErrInvalidId;
                            let msg = format_status_text(&state.status_kind);
                            set_text(state.status_label, &msg);
                        }
                    }
                }
                ID_BTN_COPY_KEY => {
                    let key = get_text(state.result_edit).trim().to_string();
                    if !key.is_empty() {
                        copy_to_clipboard(hwnd, &key);
                        state.status_kind = StatusKind::Copied;
                        let msg = format_status_text(&state.status_kind);
                        set_text(state.status_label, &msg);
                    } else {
                        state.status_kind = StatusKind::Ready;
                        let msg = format_status_text(&state.status_kind);
                        set_text(state.status_label, &msg);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut KeygenState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let _ = DeleteObject(HGDIOBJ(state.canvas_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.surface_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.sunken_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.font.0));
                let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
                let _ = Box::from_raw(state_ptr);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
