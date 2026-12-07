//! Custom Fluent-styled Font Selection Dialog.
//!
//! Provides an in-app font picker replacing the legacy Win32 ChooseFontW dialog,
//! allowing users to browse installed DirectWrite fonts, choose font sizes,
//! preview typography with real-time text rendering, and persist font choices.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, InvalidateRect, SetBkColor, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS,
    FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::SystemServices::SS_LEFT;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::core::path_utils::to_wide;
use crate::ui::i18n::t;
use crate::ui::theme::{self, ColorToken};

const ID_FONT_SEARCH: i32 = 3001;
const ID_FONT_LIST: i32 = 3002;
const ID_FONT_SIZE: i32 = 3003;
const ID_FONT_PREVIEW: i32 = 3004;
const ID_BTN_RESET: i32 = 3010;
const ID_BTN_APPLY: i32 = 3011;
const ID_BTN_CANCEL: i32 = 3012;

const PRESET_SIZES: &[u32] = &[9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 24, 28, 32];

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        (((color.rgb >> 16) & 0xFF) as u32)
            | (((color.rgb >> 8) & 0xFF) as u32) << 8
            | ((color.rgb & 0xFF) as u32) << 16,
    )
}

fn create_gdi_font(dpi: u32, family: &str, size_pt: i32, weight: i32) -> HFONT {
    let fam_to_use = if family.is_empty() { "Segoe UI" } else { family };
    let wide = to_wide(fam_to_use);
    // 1 pt = dpi / 72 pixels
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

/// Enumerate installed DirectWrite font families.
pub fn get_installed_fonts() -> Vec<String> {
    let mut fonts = Vec::new();
    unsafe {
        let factory: Result<IDWriteFactory, _> =
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED);
        if let Ok(factory) = factory {
            let mut collection: Option<IDWriteFontCollection> = None;
            if factory.GetSystemFontCollection(&mut collection, false).is_ok() {
                if let Some(col) = collection {
                    let count = col.GetFontFamilyCount();
                    let mut name_buf = vec![0u16; 128];
                    for i in 0..count {
                        if let Ok(family) = col.GetFontFamily(i) {
                            if let Ok(names) = family.GetFamilyNames() {
                                let name_count = names.GetCount();
                                if name_count > 0 {
                                    if let Ok(len) = names.GetStringLength(0) {
                                        if (len as usize) < name_buf.len() {
                                            if names.GetString(0, &mut name_buf).is_ok() {
                                                let s = String::from_utf16_lossy(&name_buf[..len as usize]);
                                                if !s.starts_with('@') && !fonts.contains(&s) {
                                                    fonts.push(s);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if fonts.is_empty() {
        fonts = vec![
            "Segoe UI Variable Text".to_string(),
            "Segoe UI".to_string(),
            "Calibri".to_string(),
            "Consolas".to_string(),
            "Arial".to_string(),
            "Microsoft YaHei".to_string(),
            "Yu Gothic".to_string(),
            "Tahoma".to_string(),
            "Verdana".to_string(),
        ];
    } else {
        fonts.sort();
    }
    fonts
}

/// Curated list of installed UI-legible fonts for the Settings Appearance picker:
/// 1. Filters out non-text symbol/icon/vertical (`@`) fonts (`Wingdings`, `Webdings`, `Marlett`,
///    `Symbol`, `Segoe MDL2 Assets`, `Segoe Fluent Icons`, `HoloLens MDL2 Assets`, etc.).
/// 2. Places modern screen-UI and CJK-complete fonts installed on this machine at the top so
///    users see crisp, harmonious English+CJK families first instead of vintage print serifs.
pub fn get_ui_curated_fonts() -> Vec<String> {
    let installed = get_installed_fonts();
    curate_ui_font_list(&installed)
}

/// Pure sorting/filtering helper for [`get_ui_curated_fonts`] (directly unit-testable).
pub fn curate_ui_font_list(installed: &[String]) -> Vec<String> {
    const RECOMMENDED_ORDER: &[&str] = &[
        "Segoe UI Variable",
        "Segoe UI Variable Text",
        "Segoe UI",
        "Microsoft JhengHei UI",
        "Microsoft JhengHei",
        "Microsoft YaHei UI",
        "Microsoft YaHei",
        "Noto Sans TC",
        "Noto Sans CJK TC",
        "Noto Sans SC",
        "Noto Sans CJK SC",
        "PingFang TC",
        "Sarasa Gothic TC",
        "Sarasa UI TC",
        "Meiryo UI",
        "Yu Gothic UI",
        "Inter",
        "Roboto",
        "Calibri",
        "Cascadia Mono",
        "Consolas",
        "Tahoma",
        "Verdana",
        "Arial",
    ];
    fn is_non_ui_symbol_font(name: &str) -> bool {
        let lower = name.trim().to_ascii_lowercase();
        lower.is_empty()
            || lower.starts_with('@')
            || lower.starts_with("wingdings")
            || lower == "webdings"
            || lower == "symbol"
            || lower == "marlett"
            || lower == "mt extra"
            || lower.starts_with("bookshelf symbol")
            || lower.starts_with("segoe mdl2")
            || lower.starts_with("segoe fluent")
            || lower.starts_with("hololens mdl2")
            || lower.starts_with("ms reference specialty")
            || lower.starts_with("ms outlook")
    }

    let mut out = Vec::with_capacity(installed.len());
    // 1. Recommended modern UI + CJK families first (preserving exact installed casing).
    for &rec in RECOMMENDED_ORDER {
        if let Some(found) = installed
            .iter()
            .find(|f| f.eq_ignore_ascii_case(rec))
        {
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(found)) {
                out.push(found.clone());
            }
        }
    }
    // 2. Remaining legible installed text fonts in alphabetical order.
    let mut rest: Vec<String> = installed
        .iter()
        .filter(|f| {
            !is_non_ui_symbol_font(f)
                && !out.iter().any(|x| x.eq_ignore_ascii_case(f))
        })
        .cloned()
        .collect();
    rest.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    out.extend(rest);
    out
}

pub struct FontSelectionResult {
    pub family: String,
    pub size: u32,
    pub applied: bool,
}

struct FontDialogState {
    all_fonts: Vec<String>,
    filtered_fonts: Vec<String>,
    selected_family: String,
    selected_size: u32,
    applied: bool,
    dpi: u32,
    hwnd: HWND,
    search_edit: HWND,
    list_box: HWND,
    size_combo: HWND,
    preview_box: HWND,
    canvas_brush: HBRUSH,
    sunken_brush: HBRUSH,
    surface_brush: HBRUSH,
    font: HFONT,
    bold_font: HFONT,
    preview_font: HFONT,
    sunken_color: COLORREF,
    text_primary: COLORREF,
    _accent_color: COLORREF,
    is_dark: bool,
}

pub fn show_font_dialog(
    parent: HWND,
    current_family: &str,
    current_size: u32,
    is_dark: bool,
    parent_dpi: u32,
) -> FontSelectionResult {
    let dpi = if parent_dpi != 0 { parent_dpi } else { 96 };
    let all_fonts = get_installed_fonts();
    let filtered_fonts = all_fonts.clone();

    let sel_family = if current_family.is_empty() {
        "Segoe UI".to_string()
    } else {
        current_family.to_string()
    };
    let sel_size = if current_size == 0 { 14 } else { current_size.clamp(8, 36) };

    let pal = if is_dark {
        theme::make_dark_palette()
    } else {
        theme::make_light_palette()
    };

    let canvas_color = to_color_ref(pal.colors[ColorToken::Canvas as usize]);
    let surface_color = to_color_ref(pal.colors[ColorToken::Surface as usize]);
    let sunken_color = to_color_ref(pal.colors[ColorToken::SurfaceSunken as usize]);
    let text_primary = to_color_ref(pal.colors[ColorToken::TextPrimary as usize]);
    let accent_color = to_color_ref(pal.colors[ColorToken::Accent as usize]);

    let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
    let surface_brush = unsafe { CreateSolidBrush(surface_color) };
    let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };

    let font = create_gdi_font(dpi, "Segoe UI", 10, FW_NORMAL.0 as i32);
    let bold_font = create_gdi_font(dpi, "Segoe UI", 11, FW_SEMIBOLD.0 as i32);
    let preview_font = create_gdi_font(dpi, &sel_family, sel_size as i32, FW_NORMAL.0 as i32);

    let mut state = FontDialogState {
        all_fonts,
        filtered_fonts,
        selected_family: sel_family,
        selected_size: sel_size,
        applied: false,
        dpi,
        hwnd: HWND::default(),
        search_edit: HWND::default(),
        list_box: HWND::default(),
        size_combo: HWND::default(),
        preview_box: HWND::default(),
        canvas_brush,
        sunken_brush,
        surface_brush,
        font,
        bold_font,
        preview_font,
        sunken_color,
        text_primary,
        _accent_color: accent_color,
        is_dark,
    };

    let state_ptr: *mut FontDialogState = &mut state;
    crate::ui::fluent_dialog::run_fluent_modal(
        parent,
        t("font.title"),
        520,
        450,
        is_dark,
        dpi,
        |hwnd, _theme| unsafe {
            (*state_ptr).hwnd = hwnd;
            init_controls(&mut *state_ptr);
        },
        |hwnd, msg, wparam, lparam, _theme| unsafe {
            handle_font_dlg_msg(&mut *state_ptr, hwnd, msg, wparam, lparam)
        },
    );

    unsafe {
        let _ = DeleteObject(HGDIOBJ(state.canvas_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.surface_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.sunken_brush.0));
        let _ = DeleteObject(HGDIOBJ(state.font.0));
        let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
        let _ = DeleteObject(HGDIOBJ(state.preview_font.0));
    }

    FontSelectionResult {
        family: state.selected_family,
        size: state.selected_size,
        applied: state.applied,
    }
}

unsafe fn init_controls(state: &mut FontDialogState) {
    let hwnd = state.hwnd;
    let dpi = state.dpi;
    let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
        .unwrap_or_default();

    let create_ctrl = |cls: &str, txt: &str, style: u32, x_dip: i32, y_dip: i32, w_dip: i32, h_dip: i32, id: i32| -> HWND {
        let c_cls = to_wide(cls);
        let c_txt = to_wide(txt);
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(c_cls.as_ptr()),
            PCWSTR::from_raw(c_txt.as_ptr()),
            WINDOW_STYLE(style | WS_CHILD.0 | WS_VISIBLE.0),
            px(x_dip),
            px(y_dip),
            px(w_dip),
            px(h_dip),
            Some(&hwnd),
            Some(&HMENU(id as usize as *mut core::ffi::c_void)),
            inst,
            None,
        ).unwrap_or_default();
        if !h.is_invalid() {
            let _ = SendMessageW(h, WM_SETFONT, WPARAM(state.font.0 as usize), LPARAM(1));
        }
        h
    };

    // Header label
    let hdr = create_ctrl("STATIC", t("font.title"), 0x0080, 20, 14, 300, 22, 0);
    let _ = SendMessageW(hdr, WM_SETFONT, WPARAM(state.bold_font.0 as usize), LPARAM(1));

    // Font Family Section
    create_ctrl("STATIC", t("font.family"), 0x0080, 20, 44, 150, 18, 0);
    state.search_edit = create_ctrl("EDIT", "", WS_BORDER.0 | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0, 20, 64, 270, 24, ID_FONT_SEARCH);
    state.list_box = create_ctrl(
        "LISTBOX",
        "",
        WS_BORDER.0 | WS_VSCROLL.0 | (LBS_NOTIFY as u32) | WS_TABSTOP.0,
        20,
        92,
        270,
        180,
        ID_FONT_LIST,
    );

    // Font Size Section
    create_ctrl("STATIC", t("font.size"), 0x0080, 310, 44, 120, 18, 0);
    state.size_combo = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0 | crate::ui::dark_controls::combo_owner_draw_bits(),
        310,
        64,
        100,
        240,
        ID_FONT_SIZE,
    );
    crate::ui::settings_dialog::apply_dark_combo_theme(state.size_combo, state.is_dark);

    let mut sel_size_idx = 4; // default ~14pt
    for (idx, &s) in PRESET_SIZES.iter().enumerate() {
        let text = to_wide(&format!("{} pt", s));
        let _ = SendMessageW(state.size_combo, CB_ADDSTRING, WPARAM(0), LPARAM(text.as_ptr() as isize));
        if s == state.selected_size {
            sel_size_idx = idx;
        }
    }
    let _ = SendMessageW(state.size_combo, CB_SETCURSEL, WPARAM(sel_size_idx), LPARAM(0));

    // Live Preview Box
    create_ctrl("STATIC", t("font.preview"), 0x0080, 20, 282, 200, 18, 0);
    state.preview_box = create_ctrl(
        "STATIC",
        t("font.sample_text"),
        WS_BORDER.0 | (SS_LEFT.0 as u32) | 0x0080,
        20,
        304,
        460,
        82,
        ID_FONT_PREVIEW,
    );
    let _ = SendMessageW(state.preview_box, WM_SETFONT, WPARAM(state.preview_font.0 as usize), LPARAM(1));

    // Footer Action Buttons
    create_ctrl("BUTTON", t("font.reset"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 20, 396, 130, 32, ID_BTN_RESET);
    create_ctrl("BUTTON", t("font.cancel"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 335, 396, 70, 32, ID_BTN_CANCEL);
    create_ctrl("BUTTON", t("font.apply"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 415, 396, 65, 32, ID_BTN_APPLY);

    // Explicit MSAA names: the edits/combo/list have no adjacent static the legacy heuristic can
    // pick up, and the owner-drawn buttons keep their caption as the native name already.
    use crate::ui::accessibility::label_control;
    label_control(state.search_edit, t("font.search_placeholder"), "");
    label_control(state.list_box, t("font.family"), "");
    label_control(state.size_combo, t("font.size"), "");
    label_control(state.preview_box, t("font.preview"), t("font.sample_text"));

    populate_font_list(state, "");
}

unsafe fn populate_font_list(state: &mut FontDialogState, filter: &str) {
    let _ = SendMessageW(state.list_box, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    let lower_filter = filter.trim().to_lowercase();
    state.filtered_fonts.clear();

    for f in &state.all_fonts {
        if lower_filter.is_empty() || f.to_lowercase().contains(&lower_filter) {
            state.filtered_fonts.push(f.clone());
        }
    }

    let mut select_idx = 0;
    for (idx, font_name) in state.filtered_fonts.iter().enumerate() {
        let wide = to_wide(font_name);
        let _ = SendMessageW(state.list_box, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        if font_name.eq_ignore_ascii_case(&state.selected_family) {
            select_idx = idx;
        }
    }

    let _ = SendMessageW(state.list_box, LB_SETCURSEL, WPARAM(select_idx), LPARAM(0));
    if let Some(name) = state.filtered_fonts.get(select_idx) {
        state.selected_family = name.clone();
    }
    update_preview(state);
}

unsafe fn update_preview(state: &mut FontDialogState) {
    if !state.preview_font.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(state.preview_font.0));
    }
    state.preview_font = create_gdi_font(
        state.dpi,
        &state.selected_family,
        state.selected_size as i32,
        FW_NORMAL.0 as i32,
    );
    let _ = SendMessageW(
        state.preview_box,
        WM_SETFONT,
        WPARAM(state.preview_font.0 as usize),
        LPARAM(1),
    );
    let _ = InvalidateRect(state.preview_box, None, true);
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

unsafe fn handle_font_dlg_msg(
    state: &mut FontDialogState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match msg {
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let is_pressed = (dis.itemState.0 & 0x0001) != 0;
            let is_disabled = (dis.itemState.0 & 0x0004) != 0;
            match dis.CtlID as i32 {
                ID_BTN_APPLY => {
                    crate::ui::theme::draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        &t("font.apply"),
                        true,
                        is_pressed,
                        is_disabled,
                        state.is_dark,
                        state.bold_font,
                    );
                    Some(LRESULT(1))
                }
                ID_BTN_CANCEL => {
                    crate::ui::theme::draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        &t("font.cancel"),
                        false,
                        is_pressed,
                        is_disabled,
                        state.is_dark,
                        state.font,
                    );
                    Some(LRESULT(1))
                }
                ID_BTN_RESET => {
                    crate::ui::theme::draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        &t("font.reset"),
                        false,
                        is_pressed,
                        is_disabled,
                        state.is_dark,
                        state.font,
                    );
                    Some(LRESULT(1))
                }
                _ => None,
            }
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            let child = HWND(lparam.0 as *mut core::ffi::c_void);
            if child == state.preview_box {
                SetBkColor(dc, state.sunken_color);
                SetTextColor(dc, state.text_primary);
                return Some(LRESULT(state.sunken_brush.0 as isize));
            }
            None
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;

            match id {
                ID_FONT_SEARCH if notify == EN_CHANGE as u16 => {
                    let search = get_text(state.search_edit);
                    populate_font_list(state, &search);
                }
                ID_FONT_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.list_box, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(font_name) = state.filtered_fonts.get(sel) {
                        state.selected_family = font_name.clone();
                        update_preview(state);
                    }
                }
                ID_FONT_SIZE if notify == CBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.size_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(&size) = PRESET_SIZES.get(sel) {
                        state.selected_size = size;
                        update_preview(state);
                    }
                }
                ID_BTN_RESET => {
                    state.selected_family = "Segoe UI".to_string();
                    state.selected_size = 14;
                    let _ = SendMessageW(state.size_combo, CB_SETCURSEL, WPARAM(4), LPARAM(0));
                    populate_font_list(state, "");
                }
                ID_BTN_APPLY => {
                    state.applied = true;
                    let _ = DestroyWindow(hwnd);
                }
                ID_BTN_CANCEL => {
                    state.applied = false;
                    let _ = DestroyWindow(hwnd);
                }
                _ => return None,
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}
