//! Single-card first-run Welcome Wizard (M5).
//!
//! Replaces the four sequential popup dialogs with a single Fluent card modal supporting
//! Back / Next / Skip navigation, live in-place language switching across all six languages,
//! device identity, receive folder selection, and receive-confirmation mode.

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ui::accessibility;
use crate::ui::fluent_dialog::{run_fluent_modal, FluentThemeResources};
use crate::ui::i18n::{t, Language};
use crate::ui::theme::draw_fluent_button;

const STEP_COUNT: usize = 5;

const ID_STEP_TITLE: i32 = 4100;
const ID_STEP_SUBTITLE: i32 = 4101;
const ID_STEP_INDICATOR: i32 = 4102;
const ID_LANG_BASE: i32 = 4110; // 6 language cards: 4110..=4115
const ID_DEVICE_EDIT: i32 = 4120;
const ID_FOLDER_EDIT: i32 = 4121;
const ID_FOLDER_BROWSE: i32 = 4122;
const ID_MODE_ASK: i32 = 4130;
const ID_MODE_AUTO: i32 = 4131;
const ID_BTN_SKIP: i32 = 4140;
const ID_BTN_BACK: i32 = 4141;
const ID_BTN_NEXT: i32 = 4142;

/// Collected choices from the Welcome Wizard.
#[derive(Debug, Clone)]
pub struct WelcomeWizardResult {
    pub completed: bool,
    pub language: Language,
    pub device_name: String,
    pub receive_dir: PathBuf,
    pub receive_confirm: String,
}

struct WizardState {
    step: usize,
    completed: bool,
    language: Language,
    device_name: String,
    receive_dir: PathBuf,
    receive_confirm: String,
    title_lbl: HWND,
    subtitle_lbl: HWND,
    indicator_lbl: HWND,
    lang_btns: [HWND; 6],
    device_edit: HWND,
    folder_edit: HWND,
    folder_browse: HWND,
    mode_ask_btn: HWND,
    mode_auto_btn: HWND,
    btn_skip: HWND,
    btn_back: HWND,
    btn_next: HWND,
    lang_fonts: [windows::Win32::Graphics::Gdi::HFONT; 6],
    lang_bold_fonts: [windows::Win32::Graphics::Gdi::HFONT; 6],
    active_font: windows::Win32::Graphics::Gdi::HFONT,
    active_bold_font: windows::Win32::Graphics::Gdi::HFONT,
}

impl Drop for WizardState {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
        for f in self.lang_fonts.iter().chain(self.lang_bold_fonts.iter()) {
            if !f.is_invalid() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

fn create_wizard_lang_font(lang: Language, dpi: u32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    use windows::Win32::Graphics::Gdi::{
        CreateFontW, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
        FF_SWISS, FW_NORMAL, FW_SEMIBOLD, OUT_DEFAULT_PRECIS,
    };
    let dpi = if dpi == 0 { 96 } else { dpi };
    let family = crate::ui::theme::resolve_installed_ui_font_for_language(lang);
    let fam = to_wide(family);
    let h = -(13 * dpi as i32 / 72);
    unsafe {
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
            PCWSTR::from_raw(fam.as_ptr()),
        )
    }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_text(hwnd: HWND, text: &str) {
    if !hwnd.is_invalid() {
        let w = to_wide(text);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(w.as_ptr()));
        }
    }
}

fn get_text(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    crate::core::path_utils::from_wide(&buf[..copied as usize])
}

fn set_visible(hwnd: HWND, visible: bool) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// Shows the single-card Welcome Wizard modal and returns the user's configuration.
pub fn show_welcome_wizard(
    owner: HWND,
    initial_language: Language,
    initial_device_name: &str,
    initial_receive_dir: PathBuf,
    initial_receive_confirm: &str,
    is_dark: bool,
    dpi: u32,
) -> WelcomeWizardResult {
    let mut state = WizardState {
        step: 0,
        completed: false,
        language: initial_language,
        device_name: initial_device_name.to_string(),
        receive_dir: initial_receive_dir,
        receive_confirm: if initial_receive_confirm.eq_ignore_ascii_case("auto") {
            "auto".to_string()
        } else {
            "ask".to_string()
        },
        title_lbl: HWND::default(),
        subtitle_lbl: HWND::default(),
        indicator_lbl: HWND::default(),
        lang_btns: [HWND::default(); 6],
        device_edit: HWND::default(),
        folder_edit: HWND::default(),
        folder_browse: HWND::default(),
        mode_ask_btn: HWND::default(),
        mode_auto_btn: HWND::default(),
        btn_skip: HWND::default(),
        btn_back: HWND::default(),
        btn_next: HWND::default(),
        lang_fonts: std::array::from_fn(|i| create_wizard_lang_font(Language::ALL[i], dpi, false)),
        lang_bold_fonts: std::array::from_fn(|i| create_wizard_lang_font(Language::ALL[i], dpi, true)),
        active_font: windows::Win32::Graphics::Gdi::HFONT::default(),
        active_bold_font: windows::Win32::Graphics::Gdi::HFONT::default(),
    };
    let init_idx = Language::ALL
        .iter()
        .position(|&l| l == initial_language)
        .unwrap_or(0);
    state.active_font = state.lang_fonts[init_idx];
    state.active_bold_font = state.lang_bold_fonts[init_idx];

    let state_ptr: *mut WizardState = &mut state;

    run_fluent_modal(
        owner,
        t("welcome.language_title"),
        540,
        360,
        is_dark,
        dpi,
        |hwnd, theme| unsafe {
            init_wizard_controls(&mut *state_ptr, hwnd, theme);
            sync_wizard_step(&mut *state_ptr, hwnd);
        },
        |hwnd, msg, wparam, lparam, theme| unsafe {
            handle_wizard_msg(&mut *state_ptr, hwnd, msg, wparam, lparam, theme)
        },
    );

    if !state.completed {
        crate::ui::i18n::set_current_language(initial_language);
    }

    WelcomeWizardResult {
        completed: state.completed,
        language: if state.completed { state.language } else { initial_language },
        device_name: state.device_name.clone(),
        receive_dir: state.receive_dir.clone(),
        receive_confirm: state.receive_confirm.clone(),
    }
}

unsafe fn init_wizard_controls(
    state: &mut WizardState,
    hwnd: HWND,
    theme: &FluentThemeResources,
) {
    let inst = GetModuleHandleW(None).unwrap_or_default();
    let mk = |cls: &str, txt: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32, bold: bool| -> HWND {
        let cw = to_wide(cls);
        let tw = to_wide(txt);
        let ctrl = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(cw.as_ptr()),
            PCWSTR::from_raw(tw.as_ptr()),
            WINDOW_STYLE(style | WS_CHILD.0 | WS_VISIBLE.0),
            theme.px(x),
            theme.px(y),
            theme.px(w),
            theme.px(h),
            Some(&hwnd),
            Some(&HMENU(id as usize as *mut _)),
            inst,
            None,
        )
        .unwrap_or_default();
        if !ctrl.is_invalid() {
            let font = if bold { theme.bold_font } else { theme.font };
            let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        ctrl
    };

    state.title_lbl = mk("STATIC", "", 0, 24, 18, 492, 24, ID_STEP_TITLE, true);
    state.subtitle_lbl = mk("STATIC", "", 0, 24, 46, 492, 42, ID_STEP_SUBTITLE, false);

    // Step 0: 6 language cards (2 columns x 3 rows)
    for (idx, lang) in Language::ALL.iter().enumerate() {
        let col = (idx % 2) as i32;
        let row = (idx / 2) as i32;
        let x = 24 + col * 252;
        let y = 104 + row * 52;
        let btn = mk(
            "BUTTON",
            lang.display_name(),
            WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
            x,
            y,
            240,
            40,
            ID_LANG_BASE + idx as i32,
            false,
        );
        accessibility::label_control(btn, lang.display_name(), "");
        state.lang_btns[idx] = btn;
    }

    // Step 1: Device name input
    state.device_edit = mk(
        "EDIT",
        &state.device_name,
        WS_BORDER.0 | WS_TABSTOP.0 | (ES_AUTOHSCROLL as u32),
        24,
        120,
        492,
        30,
        ID_DEVICE_EDIT,
        false,
    );
    accessibility::label_control(state.device_edit, t("welcome.device_title"), "");

    // Step 2: Receive folder + Browse
    let folder_str = state.receive_dir.to_string_lossy().into_owned();
    state.folder_edit = mk(
        "EDIT",
        &folder_str,
        WS_BORDER.0 | WS_TABSTOP.0 | (ES_AUTOHSCROLL as u32) | (ES_READONLY as u32),
        24,
        120,
        372,
        30,
        ID_FOLDER_EDIT,
        false,
    );
    accessibility::label_control(state.folder_edit, t("welcome.folder_title"), "");
    state.folder_browse = mk(
        "BUTTON",
        t("welcome.folder_browse"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        406,
        120,
        110,
        30,
        ID_FOLDER_BROWSE,
        false,
    );
    accessibility::label_control(state.folder_browse, t("welcome.folder_browse"), "");

    // Step 3: Receive mode cards
    state.mode_ask_btn = mk(
        "BUTTON",
        t("welcome.mode_ask"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        24,
        112,
        492,
        44,
        ID_MODE_ASK,
        false,
    );
    accessibility::label_control(state.mode_ask_btn, t("welcome.mode_ask"), "");
    state.mode_auto_btn = mk(
        "BUTTON",
        t("welcome.mode_auto"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        24,
        168,
        492,
        44,
        ID_MODE_AUTO,
        false,
    );
    accessibility::label_control(state.mode_auto_btn, t("welcome.mode_auto"), "");

    // Footer: step indicator + Skip / Back / Next
    state.indicator_lbl = mk("STATIC", "1 / 4", 0, 24, 308, 120, 22, ID_STEP_INDICATOR, false);
    state.btn_skip = mk(
        "BUTTON",
        t("settings.btn.cancel"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        210,
        302,
        92,
        32,
        ID_BTN_SKIP,
        false,
    );
    state.btn_back = mk(
        "BUTTON",
        "<",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        312,
        302,
        92,
        32,
        ID_BTN_BACK,
        false,
    );
    state.btn_next = mk(
        "BUTTON",
        t("settings.btn.ok"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        414,
        302,
        102,
        32,
        ID_BTN_NEXT,
        true,
    );
    accessibility::label_control(state.btn_skip, t("settings.btn.cancel"), "");
    accessibility::label_control(state.btn_back, "Back", "");
    accessibility::label_control(state.btn_next, t("settings.btn.ok"), "");
}

unsafe fn sync_wizard_step(state: &mut WizardState, hwnd: HWND) {
    let (title_key, msg_key) = match state.step {
        0 => ("welcome.language_title", "welcome.language_message"),
        1 => ("welcome.device_title", "welcome.device_message"),
        2 => ("welcome.folder_title", "welcome.folder_message"),
        3 => ("welcome.mode_title", "welcome.mode_message"),
        _ => ("welcome.complete_title", "welcome.complete_message"),
    };
    set_text(hwnd, t(title_key));
    set_text(state.title_lbl, t(title_key));
    set_text(state.subtitle_lbl, t(msg_key));
    set_text(
        state.indicator_lbl,
        &format!("{} / {}", state.step + 1, STEP_COUNT),
    );

    for btn in state.lang_btns {
        set_visible(btn, state.step == 0);
    }
    set_visible(state.device_edit, state.step == 1);
    set_visible(state.folder_edit, state.step == 2);
    set_visible(state.folder_browse, state.step == 2);
    set_visible(state.mode_ask_btn, state.step == 3);
    set_visible(state.mode_auto_btn, state.step == 3);

    let _ = EnableWindow(state.btn_back, state.step > 0);
    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, true);
}

unsafe fn handle_wizard_msg(
    state: &mut WizardState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    theme: &FluentThemeResources,
) -> Option<LRESULT> {
    match msg {
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let id = dis.CtlID as i32;
            let pressed = (dis.itemState.0 & 0x0001) != 0;
            let disabled = (dis.itemState.0 & 0x0004) != 0;
            if (ID_LANG_BASE..ID_LANG_BASE + 6).contains(&id) {
                let idx = (id - ID_LANG_BASE) as usize;
                let lang = Language::ALL[idx];
                let selected = state.language == lang;
                // Render each language card with its own script-matched installed CJK/Latin font
                // so Chinese/Japanese cards never render as `口` tofu boxes on English Windows.
                let card_font = if selected {
                    state.lang_bold_fonts[idx]
                } else {
                    state.lang_fonts[idx]
                };
                draw_fluent_button(
                    dis.hDC,
                    &dis.rcItem,
                    lang.display_name(),
                    selected,
                    pressed,
                    disabled,
                    theme.is_dark,
                    if !card_font.is_invalid() {
                        card_font
                    } else if selected {
                        theme.bold_font
                    } else {
                        theme.font
                    },
                );
                return Some(LRESULT(1));
            }
            let (label, primary) = match id {
                ID_FOLDER_BROWSE => (t("welcome.folder_browse").to_string(), false),
                ID_MODE_ASK => (t("welcome.mode_ask").to_string(), state.receive_confirm != "auto"),
                ID_MODE_AUTO => (t("welcome.mode_auto").to_string(), state.receive_confirm == "auto"),
                ID_BTN_SKIP => (t("settings.btn.cancel").to_string(), false),
                ID_BTN_BACK => (t("welcome.btn.back").to_string(), false),
                ID_BTN_NEXT => {
                    let text = if state.step + 1 == STEP_COUNT {
                        t("settings.btn.finish").to_string()
                    } else {
                        t("welcome.btn.next").to_string()
                    };
                    (text, true)
                }
                _ => return None,
            };
            let btn_font = if primary {
                if !state.active_bold_font.is_invalid() {
                    state.active_bold_font
                } else {
                    theme.bold_font
                }
            } else if !state.active_font.is_invalid() {
                state.active_font
            } else {
                theme.font
            };
            draw_fluent_button(
                dis.hDC,
                &dis.rcItem,
                &label,
                primary,
                pressed,
                disabled,
                theme.is_dark,
                btn_font,
            );
            Some(LRESULT(1))
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            if (ID_LANG_BASE..ID_LANG_BASE + 6).contains(&id) {
                let idx = (id - ID_LANG_BASE) as usize;
                state.language = Language::ALL[idx];
                state.active_font = state.lang_fonts[idx];
                state.active_bold_font = state.lang_bold_fonts[idx];
                crate::ui::i18n::set_current_language(state.language);
                // Rebind GDI STATIC/EDIT controls to the newly selected language's installed font
                // immediately so switching English -> CJK never leaves labels showing `口`.
                if !state.active_bold_font.is_invalid() && !state.title_lbl.is_invalid() {
                    let _ = SendMessageW(
                        state.title_lbl,
                        WM_SETFONT,
                        WPARAM(state.active_bold_font.0 as usize),
                        LPARAM(1),
                    );
                }
                if !state.active_font.is_invalid() {
                    for ctrl in [
                        state.subtitle_lbl,
                        state.indicator_lbl,
                        state.device_edit,
                        state.folder_edit,
                    ] {
                        if !ctrl.is_invalid() {
                            let _ = SendMessageW(
                                ctrl,
                                WM_SETFONT,
                                WPARAM(state.active_font.0 as usize),
                                LPARAM(1),
                            );
                        }
                    }
                }
                let title_w = to_wide(t("welcome.language_title"));
                let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(title_w.as_ptr()));
                sync_wizard_step(state, hwnd);
                for btn in state.lang_btns {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(btn, None, true);
                }
                for btn in [
                    state.btn_skip,
                    state.btn_back,
                    state.btn_next,
                    state.folder_browse,
                    state.mode_ask_btn,
                    state.mode_auto_btn,
                ] {
                    if !btn.is_invalid() {
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(btn, None, true);
                    }
                }
                return Some(LRESULT(0));
            }
            match id {
                ID_FOLDER_BROWSE => {
                    if let Some(dir) = crate::ui::dialogs::browse_for_folder(hwnd) {
                        state.receive_dir = PathBuf::from(&dir);
                        set_text(state.folder_edit, &dir);
                    }
                    Some(LRESULT(0))
                }
                ID_MODE_ASK => {
                    state.receive_confirm = "ask".to_string();
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(state.mode_ask_btn, None, true);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(state.mode_auto_btn, None, true);
                    Some(LRESULT(0))
                }
                ID_MODE_AUTO => {
                    state.receive_confirm = "auto".to_string();
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(state.mode_ask_btn, None, true);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(state.mode_auto_btn, None, true);
                    Some(LRESULT(0))
                }
                ID_BTN_BACK => {
                    if state.step == 1 {
                        let txt = get_text(state.device_edit).trim().to_string();
                        if !txt.is_empty() {
                            state.device_name = txt;
                        }
                    }
                    if state.step > 0 {
                        state.step -= 1;
                        sync_wizard_step(state, hwnd);
                    }
                    Some(LRESULT(0))
                }
                ID_BTN_NEXT => {
                    if state.step == 1 {
                        let txt = get_text(state.device_edit).trim().to_string();
                        if !txt.is_empty() {
                            state.device_name = txt;
                        }
                    }
                    if state.step + 1 < STEP_COUNT {
                        state.step += 1;
                        sync_wizard_step(state, hwnd);
                    } else {
                        state.completed = true;
                        let _ = DestroyWindow(hwnd);
                    }
                    Some(LRESULT(0))
                }
                ID_BTN_SKIP => {
                    let _ = DestroyWindow(hwnd);
                    Some(LRESULT(0))
                }
                _ => None,
            }
        }
        _ => None,
    }
}
