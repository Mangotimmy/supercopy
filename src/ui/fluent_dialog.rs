//! Shared Fluent message dialog used by the simple application prompts.
//!
//! This is the first piece of the shared Fluent dialog engine: a native, dark, DPI-aware modal
//! with a measured multi-line message and owner-drawn primary/secondary buttons. It replaces the
//! legacy `MessageBoxW` paths (`show_info`, `show_warning`, `show_error`, `confirm`) and is the
//! host that the remaining dialogs will migrate onto. Text inputs/list editors are added by the
//! following milestones through the same window class/state.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC, ReleaseDC,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT, DT_WORDBREAK, FF_SWISS, FW_NORMAL, FW_SEMIBOLD,
    HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetActiveWindow, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::Win32::UI::WindowsAndMessaging::HMENU;

use crate::ui::accessibility;
use crate::ui::theme::{self, draw_fluent_button, draw_fluent_danger_button, ColorToken};

const CLASS_NAME: &str = "SuperCopyFluentMessageDialog";
const MODAL_HOST_CLASS_NAME: &str = "SuperCopyFluentModalHost";
const ID_FIRST_BUTTON: i32 = 100;
const ID_COPY_BUTTON: i32 = 98;
const ID_CHECKBOX: i32 = 99;
const ID_FIRST_FIELD: i32 = 1000;

/// Visual and audible severity level for Fluent message/confirm dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogSeverity {
    #[default]
    Info,
    Warning,
    Error,
}

static UI_DARK_MODE: AtomicBool = AtomicBool::new(true);
static UI_SOUNDS_ENABLED: AtomicBool = AtomicBool::new(true);

/// Updates the active UI dark-mode flag used by shared message/confirm dialogs.
pub fn set_ui_dark_mode(is_dark: bool) {
    UI_DARK_MODE.store(is_dark, Ordering::Relaxed);
}

/// Returns the active UI dark-mode flag for shared message/confirm dialogs.
pub fn current_ui_dark_mode() -> bool {
    UI_DARK_MODE.load(Ordering::Relaxed)
}

/// Updates whether scoped Windows warning/notification sounds are enabled (`settings.play_sounds`).
pub fn set_ui_sounds_enabled(enabled: bool) {
    UI_SOUNDS_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Returns whether scoped Windows warning/notification sounds are enabled.
pub fn ui_sounds_enabled() -> bool {
    UI_SOUNDS_ENABLED.load(Ordering::Relaxed)
}

/// Plays the Windows warning sound for warning/error action dialogs when `play_sounds` is enabled.
pub fn play_warning_sound() {
    if ui_sounds_enabled() {
        unsafe {
            let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(
                windows::Win32::UI::WindowsAndMessaging::MB_ICONEXCLAMATION,
            );
        }
    }
}

/// Plays the Windows error sound for critical error dialogs when `play_sounds` is enabled.
pub fn play_error_sound() {
    if ui_sounds_enabled() {
        unsafe {
            let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(
                windows::Win32::UI::WindowsAndMessaging::MB_ICONHAND,
            );
        }
    }
}

/// One owner-drawn action button.
#[derive(Debug, Clone)]
pub struct FluentButton {
    pub label: String,
    pub primary: bool,
    pub danger: bool,
}

/// Optional single-line text input shown below the message.
#[derive(Debug, Clone)]
pub struct FluentInput {
    pub initial: String,
}

/// Result of a Fluent dialog: clicked button index, optional input text, and optional checkbox state.
#[derive(Debug, Clone, Default)]
pub struct FluentDialogResult {
    pub button_index: usize,
    pub input: String,
    pub checked: bool,
}

/// Message dialog description. `message` may contain `\n`; it is measured and word-wrapped.
#[derive(Debug, Clone)]
pub struct FluentDialogSpec {
    pub title: String,
    pub message: String,
    pub buttons: Vec<FluentButton>,
    pub input: Option<FluentInput>,
    pub severity: DialogSeverity,
    pub default_focus: Option<usize>,
    pub checkbox: Option<(String, bool)>,
    pub scrollable: bool,
    pub copy_button: bool,
    pub width_dip: i32,
}

impl FluentDialogSpec {
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            buttons: Vec::new(),
            input: None,
            severity: DialogSeverity::Info,
            default_focus: None,
            checkbox: None,
            scrollable: false,
            copy_button: false,
            width_dip: 460,
        }
    }

    pub fn button(mut self, label: impl Into<String>, primary: bool) -> Self {
        self.buttons.push(FluentButton {
            label: label.into(),
            primary,
            danger: false,
        });
        self
    }

    pub fn danger_button(mut self, label: impl Into<String>) -> Self {
        self.buttons.push(FluentButton {
            label: label.into(),
            primary: true,
            danger: true,
        });
        self
    }

    pub fn input(mut self, initial: impl Into<String>) -> Self {
        self.input = Some(FluentInput {
            initial: initial.into(),
        });
        self
    }

    pub fn severity(mut self, severity: DialogSeverity) -> Self {
        self.severity = severity;
        self
    }

    pub fn default_focus(mut self, index: usize) -> Self {
        self.default_focus = Some(index);
        self
    }

    pub fn checkbox(mut self, label: impl Into<String>, initial: bool) -> Self {
        self.checkbox = Some((label.into(), initial));
        self
    }

    pub fn scrollable(mut self, scrollable: bool) -> Self {
        self.scrollable = scrollable;
        self
    }

    pub fn copy_button(mut self, enabled: bool) -> Self {
        self.copy_button = enabled;
        self
    }

    pub fn width_dip(mut self, width: i32) -> Self {
        self.width_dip = width.max(380);
        self
    }
}

/// Computes the initial focused button index for a Fluent dialog.
pub fn resolve_default_focus(spec: &FluentDialogSpec) -> Option<usize> {
    if spec.buttons.is_empty() {
        return None;
    }
    match spec.default_focus {
        Some(idx) if idx < spec.buttons.len() => Some(idx),
        _ => Some(spec.buttons.len() - 1),
    }
}

fn copy_plain_text_to_clipboard(owner: HWND, text: &str) {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT_FMT: u32 = 13;

    let wide = to_wide(text);
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(Some(&owner)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(
                    CF_UNICODETEXT_FMT,
                    windows::Win32::Foundation::HANDLE(hmem.0),
                );
            }
        }
        let _ = CloseClipboard();
    }
}

fn normalize_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

/// Shows a Fluent modal and returns the clicked button index (primary/OK is last by convention).
pub fn show_fluent_message(
    owner: HWND,
    spec: &FluentDialogSpec,
    is_dark: bool,
    dpi: u32,
) -> Option<usize> {
    show_fluent_dialog(owner, spec, is_dark, dpi).map(|result| result.button_index)
}

/// Shows a Fluent modal (message + optional single-line input) and returns the result.
pub fn show_fluent_dialog(
    owner: HWND,
    spec: &FluentDialogSpec,
    is_dark: bool,
    dpi: u32,
) -> Option<FluentDialogResult> {
    if spec.buttons.is_empty() {
        return None;
    }
    let dip_w: i32 = spec.width_dip.max(420);
    let dpi = if dpi == 0 { 96 } else { dpi };
    let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let pal = if is_dark {
        theme::make_dark_palette()
    } else {
        theme::make_light_palette()
    };
    let to_cr = |c: theme::Color| -> COLORREF {
        COLORREF(
            ((c.rgb >> 16) & 0xFF) | (((c.rgb >> 8) & 0xFF) << 8) | ((c.rgb & 0xFF) << 16),
        )
    };
    let canvas_color = to_cr(pal.colors[ColorToken::Canvas as usize]);
    let sunken_color = to_cr(pal.colors[ColorToken::SurfaceSunken as usize]);
    let text_color = to_cr(pal.colors[ColorToken::TextPrimary as usize]);
    let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
    let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };

    let mk_font = |weight: i32| -> HFONT {
        let fam = to_wide(theme::resolve_installed_ui_font());
        let h = -(13 * dpi as i32 / 72);
        unsafe {
            CreateFontW(
                h,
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
                PCWSTR::from_raw(fam.as_ptr()),
            )
        }
    };
    let font = mk_font(FW_NORMAL.0 as i32);
    let bold_font = mk_font(FW_SEMIBOLD.0 as i32);

    let has_badge = spec.severity != DialogSeverity::Info;
    let content_left_dip = if has_badge { 58 } else { 20 };
    let text_width_dip = (dip_w - content_left_dip - 20).max(260);

    // Measure the message with the real font so the bottom line is never clipped.
    let message_wide = to_wide(&spec.message);
    let mut measure_text = message_wide.clone();
    let measure_height = unsafe {
        let screen = GetDC(None);
        let mem = windows::Win32::Graphics::Gdi::CreateCompatibleDC(screen);
        let old = SelectObject(mem, HGDIOBJ(font.0));
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: px(text_width_dip),
            bottom: 0,
        };
        let _ = DrawTextW(mem, &mut measure_text, &mut rc, DT_CALCRECT | DT_WORDBREAK);
        let h = (rc.bottom - rc.top).max(px(28));
        SelectObject(mem, old);
        let _ = windows::Win32::Graphics::Gdi::DeleteDC(mem);
        let _ = ReleaseDC(None, screen);
        h
    };
    let use_scrollable = spec.scrollable || measure_height > px(320);
    let show_copy_btn = spec.copy_button || use_scrollable;
    let message_h = if use_scrollable {
        measure_height.clamp(px(140), px(380))
    } else {
        measure_height.min(px(340))
    };
    let button_h = px(32);
    let input = spec.input.clone();
    let input_block = if input.is_some() {
        px(10) + px(28)
    } else {
        0
    };
    let checkbox_block = if spec.checkbox.is_some() {
        px(10) + px(24)
    } else {
        0
    };
    let top_pad = px(20);
    let client_h = top_pad + message_h + input_block + checkbox_block + px(18) + button_h + px(16);
    let buttons = spec.buttons.clone();

    struct State {
        is_dark: bool,
        dpi: u32,
        severity: DialogSeverity,
        canvas_brush: HBRUSH,
        sunken_brush: HBRUSH,
        canvas_color: COLORREF,
        sunken_color: COLORREF,
        text_color: COLORREF,
        font: HFONT,
        bold_font: HFONT,
        buttons: Vec<FluentButton>,
        result: Option<usize>,
        edit: HWND,
        checkbox: HWND,
        input_text: String,
        checked: bool,
        message_text: String,
        copy_label: String,
        copied_label: String,
        copy_btn: HWND,
        copied_feedback: bool,
    }
    let copy_label = crate::ui::i18n::t("dialog.btn.copy").to_string();
    let copy_label = if copy_label == "dialog.btn.copy" || copy_label.is_empty() {
        "Copy".to_string()
    } else {
        copy_label
    };
    let copied_label = crate::ui::i18n::t("dialog.btn.copied").to_string();
    let copied_label = if copied_label == "dialog.btn.copied" || copied_label.is_empty() {
        "Copied".to_string()
    } else {
        copied_label
    };
    let mut state = Box::new(State {
        is_dark,
        dpi,
        severity: spec.severity,
        canvas_brush,
        sunken_brush,
        canvas_color,
        sunken_color,
        text_color,
        font,
        bold_font,
        buttons,
        result: None,
        edit: HWND::default(),
        checkbox: HWND::default(),
        input_text: String::new(),
        checked: spec.checkbox.as_ref().map(|(_, v)| *v).unwrap_or(false),
        message_text: spec.message.clone(),
        copy_label,
        copied_label,
        copy_btn: HWND::default(),
        copied_feedback: false,
    });

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
        match msg {
            WM_CREATE => {
                let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
                unsafe {
                    crate::ui::ffi_safety::set_window_long_ptr(
                        hwnd,
                        GWLP_USERDATA,
                        cs.lpCreateParams as isize,
                    );
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                if lparam.0 != 0 {
                    let suggested = unsafe { &*(lparam.0 as *const RECT) };
                    unsafe {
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
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                if !ptr.is_null() {
                    let st = unsafe { &*ptr };
                    let mut client = RECT::default();
                    let _ = unsafe { GetClientRect(hwnd, &mut client) };
                    let hdc = HDC(wparam.0 as *mut _);
                    unsafe {
                        FillRect(hdc, &client, st.canvas_brush);
                        if st.severity != DialogSeverity::Info {
                            let accent_cr = match st.severity {
                                DialogSeverity::Warning => {
                                    if st.is_dark { COLORREF(0x0000B9FF) } else { COLORREF(0x00007A9D) }
                                }
                                DialogSeverity::Error => COLORREF(0x001C2BC4),
                                DialogSeverity::Info => COLORREF(0x00BD6C0F),
                            };
                            let bar_h = (4 * st.dpi as i32 / 96).max(3);
                            let bar = RECT {
                                left: 0,
                                top: 0,
                                right: client.right,
                                bottom: bar_h,
                            };
                            let bar_brush = CreateSolidBrush(accent_cr);
                            FillRect(hdc, &bar, bar_brush);
                            let bx = 18 * st.dpi as i32 / 96;
                            let by = 18 * st.dpi as i32 / 96;
                            let bsz = 28 * st.dpi as i32 / 96;
                            let pen = windows::Win32::Graphics::Gdi::CreatePen(
                                windows::Win32::Graphics::Gdi::PS_SOLID,
                                1,
                                accent_cr,
                            );
                            let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
                            let old_b = SelectObject(hdc, HGDIOBJ(bar_brush.0));
                            let _ = windows::Win32::Graphics::Gdi::Ellipse(
                                hdc,
                                bx,
                                by,
                                bx + bsz,
                                by + bsz,
                            );
                            SelectObject(hdc, old_b);
                            SelectObject(hdc, old_p);
                            let _ = DeleteObject(HGDIOBJ(pen.0));
                            let _ = DeleteObject(HGDIOBJ(bar_brush.0));

                            let glyph = match st.severity {
                                DialogSeverity::Warning => "!",
                                DialogSeverity::Error => "X",
                                DialogSeverity::Info => "i",
                            };
                            let mut gw = to_wide(glyph);
                            let mut grc = RECT {
                                left: bx,
                                top: by,
                                right: bx + bsz,
                                bottom: by + bsz,
                            };
                            let old_f = SelectObject(hdc, HGDIOBJ(st.bold_font.0));
                            SetBkMode(hdc, TRANSPARENT);
                            SetTextColor(
                                hdc,
                                if st.severity == DialogSeverity::Warning && st.is_dark {
                                    COLORREF(0x00141414)
                                } else {
                                    COLORREF(0x00FFFFFF)
                                },
                            );
                            let _ = DrawTextW(
                                hdc,
                                &mut gw,
                                &mut grc,
                                windows::Win32::Graphics::Gdi::DT_CENTER
                                    | windows::Win32::Graphics::Gdi::DT_VCENTER
                                    | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
                            );
                            SelectObject(hdc, old_f);
                        }
                    }
                    return LRESULT(1);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CTLCOLORSTATIC => {
                if !ptr.is_null() {
                    let st = unsafe { &*ptr };
                    let hdc = HDC(wparam.0 as *mut _);
                    let ctl = HWND(lparam.0 as *mut _);
                    if ctl == st.edit {
                        unsafe {
                            SetBkColor(hdc, st.sunken_color);
                            SetTextColor(hdc, st.text_color);
                        }
                        return LRESULT(st.sunken_brush.0 as isize);
                    }
                    unsafe {
                        SetBkMode(hdc, TRANSPARENT);
                        SetBkColor(hdc, st.canvas_color);
                        SetTextColor(hdc, st.text_color);
                    }
                    return LRESULT(st.canvas_brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CTLCOLORBTN => {
                if !ptr.is_null() {
                    let st = unsafe { &*ptr };
                    let hdc = HDC(wparam.0 as *mut _);
                    unsafe {
                        SetBkMode(hdc, TRANSPARENT);
                        SetBkColor(hdc, st.canvas_color);
                        SetTextColor(hdc, st.text_color);
                    }
                    return LRESULT(st.canvas_brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CTLCOLOREDIT => {
                if !ptr.is_null() {
                    let st = unsafe { &*ptr };
                    let hdc = HDC(wparam.0 as *mut _);
                    unsafe {
                        SetBkColor(hdc, st.sunken_color);
                        SetTextColor(hdc, st.text_color);
                    }
                    return LRESULT(st.sunken_brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DRAWITEM => {
                if !ptr.is_null() {
                    let st = unsafe { &*ptr };
                    let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                    let ctl_id = dis.CtlID as i32;
                    let pressed = (dis.itemState.0 & 0x0001) != 0;
                    let disabled = (dis.itemState.0 & 0x0004) != 0;
                    let focused = (dis.itemState.0 & 0x0010) != 0;
                    if ctl_id == ID_COPY_BUTTON {
                        let label = if st.copied_feedback {
                            &st.copied_label
                        } else {
                            &st.copy_label
                        };
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            label,
                            false,
                            pressed,
                            disabled,
                            st.is_dark,
                            st.font,
                        );
                        if focused {
                            unsafe {
                                let _ = windows::Win32::Graphics::Gdi::DrawFocusRect(
                                    dis.hDC,
                                    &RECT {
                                        left: dis.rcItem.left + 3,
                                        top: dis.rcItem.top + 3,
                                        right: dis.rcItem.right - 3,
                                        bottom: dis.rcItem.bottom - 3,
                                    },
                                );
                            }
                        }
                        return LRESULT(1);
                    }
                    let index = ctl_id - ID_FIRST_BUTTON;
                    if index >= 0 && (index as usize) < st.buttons.len() {
                        let button = &st.buttons[index as usize];
                        if button.danger {
                            draw_fluent_danger_button(
                                dis.hDC,
                                &dis.rcItem,
                                &button.label,
                                pressed,
                                disabled,
                                st.is_dark,
                                st.bold_font,
                            );
                        } else {
                            draw_fluent_button(
                                dis.hDC,
                                &dis.rcItem,
                                &button.label,
                                button.primary,
                                pressed,
                                disabled,
                                st.is_dark,
                                if button.primary { st.bold_font } else { st.font },
                            );
                        }
                        if focused {
                            unsafe {
                                let _ = windows::Win32::Graphics::Gdi::DrawFocusRect(
                                    dis.hDC,
                                    &RECT {
                                        left: dis.rcItem.left + 3,
                                        top: dis.rcItem.top + 3,
                                        right: dis.rcItem.right - 3,
                                        bottom: dis.rcItem.bottom - 3,
                                    },
                                );
                            }
                        }
                        return LRESULT(1);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_COMMAND => {
                if !ptr.is_null() {
                    let st = unsafe { &mut *ptr };
                    let id = (wparam.0 & 0xFFFF) as i32;
                    if id == ID_COPY_BUTTON {
                        copy_plain_text_to_clipboard(hwnd, &st.message_text);
                        st.copied_feedback = true;
                        if !st.copy_btn.is_invalid() {
                            unsafe {
                                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                    st.copy_btn,
                                    None,
                                    true,
                                );
                            }
                        }
                        return LRESULT(0);
                    }
                    let index = id - ID_FIRST_BUTTON;
                    if index >= 0 && (index as usize) < st.buttons.len() {
                        st.result = Some(index as usize);
                        if !st.edit.is_invalid() && st.input_text.is_empty() {
                            let style_bits = unsafe { GetWindowLongW(st.edit, GWL_STYLE) as u32 };
                            if (style_bits & (ES_READONLY as u32)) == 0 {
                                st.input_text = window_text(st.edit);
                            }
                        }
                        if !st.checkbox.is_invalid() {
                            let chk = unsafe { SendMessageW(st.checkbox, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 };
                            st.checked = chk == BST_CHECKED.0 as isize;
                        }
                        let _ = unsafe { DestroyWindow(hwnd) };
                        return LRESULT(0);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_GETOBJECT => {
                if let Some(res) = accessibility::dialog_wm_getobject(hwnd, wparam, lparam) {
                    return res;
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    static REGISTER: Once = Once::new();
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let class_wide = to_wide(CLASS_NAME);
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });

    let mut owner_rect = RECT::default();
    if !owner.is_invalid() {
        unsafe {
            let _ = GetWindowRect(owner, &mut owner_rect);
        }
    }
    let mut win_rc = RECT {
        left: 0,
        top: 0,
        right: px(dip_w),
        bottom: client_h,
    };
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let _ = crate::ui::win_compat::adjust_window_rect_for_dpi(
        &mut win_rc,
        style,
        false,
        ex_style,
        dpi,
    );
    let dlg_w = win_rc.right - win_rc.left;
    let dlg_h = win_rc.bottom - win_rc.top;
    let dlg_x = if owner_rect.right > owner_rect.left {
        owner_rect.left + (owner_rect.right - owner_rect.left - dlg_w) / 2
    } else {
        CW_USEDEFAULT
    };
    let dlg_y = if owner_rect.bottom > owner_rect.top {
        owner_rect.top + (owner_rect.bottom - owner_rect.top - dlg_h) / 2
    } else {
        CW_USEDEFAULT
    };

    let state_ptr = &mut *state as *mut State as *const core::ffi::c_void;
    let title_wide = to_wide(&spec.title);
    let created = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR::from_raw(class_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            style,
            dlg_x,
            dlg_y,
            dlg_w,
            dlg_h,
            Some(&owner),
            None,
            hinstance,
            Some(state_ptr),
        )
    };
    let Ok(dlg) = created else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(canvas_brush.0));
            let _ = DeleteObject(HGDIOBJ(sunken_brush.0));
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bold_font.0));
        }
        return None;
    };
    crate::ui::main_window::update_window_dark_mode(dlg, is_dark);

    let static_class = to_wide("STATIC");
    let edit_class = to_wide("EDIT");
    let button_class = to_wide("BUTTON");
    let lbl = if use_scrollable {
        let crlf_wide = to_wide(&normalize_crlf(&spec.message));
        let viewer = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(edit_class.as_ptr()),
                PCWSTR::from_raw(crlf_wide.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | WS_TABSTOP
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                px(content_left_dip),
                px(18),
                px(text_width_dip),
                message_h,
                Some(&dlg),
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        unsafe {
            SendMessageW(viewer, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        if input.is_none() {
            state.edit = viewer;
        }
        viewer
    } else {
        let msg_wide = to_wide(&spec.message);
        let st_lbl = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(static_class.as_ptr()),
                PCWSTR::from_raw(msg_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                px(content_left_dip),
                px(18),
                px(text_width_dip),
                message_h,
                Some(&dlg),
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        unsafe {
            SendMessageW(st_lbl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        st_lbl
    };

    let mut cur_y = top_pad + message_h;
    let mut edit_hwnd = HWND::default();
    if let Some(input) = &input {
        let initial = to_wide(&input.initial);
        edit_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(edit_class.as_ptr()),
                PCWSTR::from_raw(initial.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_TABSTOP
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                px(content_left_dip),
                cur_y + px(10),
                px(text_width_dip),
                px(28),
                Some(&dlg),
                None,
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        unsafe {
            SendMessageW(edit_hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            SendMessageW(edit_hwnd, 0x00B1, WPARAM(0), LPARAM(-1));
        }
        state.edit = edit_hwnd;
        cur_y += px(10) + px(28);
    }

    let mut checkbox_hwnd = HWND::default();
    if let Some((chk_label, initial_checked)) = &spec.checkbox {
        let chk_wide = to_wide(chk_label);
        checkbox_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(button_class.as_ptr()),
                PCWSTR::from_raw(chk_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                px(content_left_dip),
                cur_y + px(10),
                px(text_width_dip),
                px(24),
                Some(&dlg),
                Some(&HMENU(ID_CHECKBOX as isize as *mut _)),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        if is_dark && !checkbox_hwnd.is_invalid() {
            crate::ui::dark_controls::disable_theming(checkbox_hwnd);
        }
        unsafe {
            SendMessageW(
                checkbox_hwnd,
                BM_SETCHECK,
                WPARAM(if *initial_checked { BST_CHECKED.0 as usize } else { BST_UNCHECKED.0 as usize }),
                LPARAM(0),
            );
        }
        state.checkbox = checkbox_hwnd;
        cur_y += px(10) + px(24);
    }

    let count = spec.buttons.len();
    let gap = px(8);
    let copy_btn_w = if show_copy_btn { px(96) } else { 0 };
    let btn_widths: Vec<i32> = spec
        .buttons
        .iter()
        .map(|b| {
            let est_dip: i32 = b
                .label
                .chars()
                .map(|c| if c as u32 > 0x7F { 15 } else { 8 })
                .sum::<i32>()
                + 28;
            px(est_dip.max(96))
        })
        .collect();
    let total: i32 = btn_widths.iter().sum::<i32>() + (count.saturating_sub(1) as i32) * gap;
    let left_reserved = if show_copy_btn { copy_btn_w + px(16) } else { 0 };
    // Widen the dialog automatically if the button row needs more horizontal room.
    let min_client_w = left_reserved + total + px(40);
    let eff_client_w = px(dip_w).max(min_client_w);
    if eff_client_w > px(dip_w) {
        let mut new_rc = RECT {
            left: 0,
            top: 0,
            right: eff_client_w,
            bottom: client_h,
        };
        let _ = crate::ui::win_compat::adjust_window_rect_for_dpi(
            &mut new_rc,
            style,
            false,
            ex_style,
            dpi,
        );
        unsafe {
            let nw = new_rc.right - new_rc.left;
            let nh = new_rc.bottom - new_rc.top;
            let nx = if owner_rect.right > owner_rect.left {
                owner_rect.left + (owner_rect.right - owner_rect.left - nw) / 2
            } else {
                dlg_x
            };
            let _ = SetWindowPos(dlg, None, nx, dlg_y, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
            let new_text_w = eff_client_w - px(content_left_dip) - px(20);
            let _ = SetWindowPos(lbl, None, px(content_left_dip), px(18), new_text_w, message_h, SWP_NOZORDER | SWP_NOACTIVATE);
            if !edit_hwnd.is_invalid() {
                let _ = SetWindowPos(edit_hwnd, None, px(content_left_dip), top_pad + message_h + px(10), new_text_w, px(28), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if !checkbox_hwnd.is_invalid() {
                let _ = SetWindowPos(checkbox_hwnd, None, px(content_left_dip), cur_y - px(24), new_text_w, px(24), SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
    let btn_y = cur_y + px(18);
    if show_copy_btn {
        let copy_wide = to_wide(&state.copy_label);
        let h_copy = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(button_class.as_ptr()),
                PCWSTR::from_raw(copy_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                px(20),
                btn_y,
                copy_btn_w,
                button_h,
                Some(&dlg),
                Some(&HMENU(ID_COPY_BUTTON as isize as *mut _)),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        unsafe {
            SendMessageW(h_copy, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        state.copy_btn = h_copy;
    }
    let mut cur_x = eff_client_w - px(20) - total;
    let mut handles = Vec::with_capacity(count);
    for (i, button) in spec.buttons.iter().enumerate() {
        let bw = btn_widths[i];
        let wide = to_wide(&button.label);
        let h = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(button_class.as_ptr()),
                PCWSTR::from_raw(wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                cur_x,
                btn_y,
                bw,
                button_h,
                Some(&dlg),
                Some(&HMENU((ID_FIRST_BUTTON + i as i32) as isize as *mut _)),
                hinstance,
                None,
            )
            .unwrap_or_default()
        };
        cur_x += bw + gap;
        unsafe {
            SendMessageW(
                h,
                WM_SETFONT,
                WPARAM(if button.primary || button.danger { bold_font } else { font }.0 as usize),
                LPARAM(1),
            );
        }
        handles.push(h);
    }

    let default_focus_idx = resolve_default_focus(spec);
    if !owner.is_invalid() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        if AnimateWindow(dlg, 130, AW_BLEND).is_err() {
            let _ = ShowWindow(dlg, SW_SHOW);
        }
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(dlg, None, true);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(dlg);
        if !edit_hwnd.is_invalid() {
            let _ = SetFocus(edit_hwnd);
        } else if let Some(idx) = default_focus_idx.and_then(|i| handles.get(i)) {
            let _ = SetFocus(*idx);
        } else if let Some(last) = handles.last() {
            let _ = SetFocus(*last);
        }
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if !ret.as_bool() || ret.0 == -1 {
            break;
        }
        if msg.message == WM_KEYDOWN {
            if msg.wParam.0 == VK_ESCAPE.0 as usize {
                unsafe {
                    let _ = DestroyWindow(dlg);
                }
                break;
            }
            if msg.wParam.0 == VK_RETURN.0 as usize {
                let focused = unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::GetFocus()
                };
                let focused_id = if !focused.is_invalid() {
                    unsafe { windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(focused) }
                } else {
                    0
                };
                if focused_id == ID_COPY_BUTTON {
                    copy_plain_text_to_clipboard(dlg, &state.message_text);
                    state.copied_feedback = true;
                    if !state.copy_btn.is_invalid() {
                        unsafe {
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                state.copy_btn,
                                None,
                                true,
                            );
                        }
                    }
                    continue;
                }
                let focused_btn_idx = if focused_id >= ID_FIRST_BUTTON
                    && ((focused_id - ID_FIRST_BUTTON) as usize) < count
                {
                    Some((focused_id - ID_FIRST_BUTTON) as usize)
                } else {
                    None
                };
                state.result = focused_btn_idx.or(default_focus_idx);
                if !edit_hwnd.is_invalid() {
                    state.input_text = window_text(edit_hwnd);
                }
                if !checkbox_hwnd.is_invalid() {
                    let chk = unsafe { SendMessageW(checkbox_hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 };
                    state.checked = chk == BST_CHECKED.0 as isize;
                }
                unsafe {
                    let _ = DestroyWindow(dlg);
                }
                break;
            }
        }
        unsafe {
            if !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if !unsafe { IsWindow(dlg) }.as_bool() {
            break;
        }
    }

    if !owner.is_invalid() {
        unsafe {
            let _ = EnableWindow(owner, true);
            let _ = SetActiveWindow(owner);
        }
    }
    unsafe {
        let _ = DestroyWindow(dlg);
        let _ = DeleteObject(HGDIOBJ(canvas_brush.0));
        let _ = DeleteObject(HGDIOBJ(sunken_brush.0));
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(bold_font.0));
    }
    state.result.map(|button_index| FluentDialogResult {
        button_index,
        input: state.input_text.clone(),
        checked: state.checked,
    })
}

fn window_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    crate::core::path_utils::from_wide(&buf[..copied as usize])
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Shows a one-button Fluent information dialog using the current application theme.
pub fn show_message(owner: HWND, title: &str, message: &str) -> Option<usize> {
    show_message_themed(owner, title, message, current_ui_dark_mode())
}

/// Shows a one-button Fluent information dialog with an explicit light/dark palette.
pub fn show_message_themed(
    owner: HWND,
    title: &str,
    message: &str,
    is_dark: bool,
) -> Option<usize> {
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    show_fluent_message(owner, &spec, is_dark, dpi)
}

/// Shows a Fluent warning dialog with amber badge + scoped warning sound.
pub fn show_warning_message(owner: HWND, title: &str, message: &str) -> Option<usize> {
    play_warning_sound();
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .severity(DialogSeverity::Warning)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    show_fluent_message(owner, &spec, current_ui_dark_mode(), dpi)
}

/// Shows a Fluent error dialog with crimson badge + scoped error sound + copy button on long errors.
pub fn show_error_message(owner: HWND, title: &str, message: &str) -> Option<usize> {
    play_error_sound();
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .severity(DialogSeverity::Error)
        .copy_button(message.len() > 140)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    show_fluent_message(owner, &spec, current_ui_dark_mode(), dpi)
}

/// Shows a wide scrollable Fluent report dialog (e.g. Pre-flight / Diff Preview) with Copy support.
pub fn show_scrollable_report(
    owner: HWND,
    title: &str,
    message: &str,
    severity: DialogSeverity,
) -> Option<usize> {
    match severity {
        DialogSeverity::Warning => play_warning_sound(),
        DialogSeverity::Error => play_error_sound(),
        DialogSeverity::Info => {}
    }
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .severity(severity)
        .scrollable(true)
        .copy_button(true)
        .width_dip(620)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    show_fluent_message(owner, &spec, current_ui_dark_mode(), dpi)
}

/// Shows a destructive confirmation dialog with danger-red button, warning sound, and SAFE default
/// focus on Cancel (index 0) so pressing Enter cannot confirm irreversible deletion accidentally.
pub fn confirm_danger_message(
    owner: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
) -> bool {
    play_warning_sound();
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .severity(DialogSeverity::Warning)
        .button(crate::ui::i18n::t("settings.btn.cancel"), false)
        .danger_button(confirm_label)
        .default_focus(0);
    show_fluent_message(owner, &spec, current_ui_dark_mode(), dpi) == Some(1)
}

/// Shows a destructive confirmation dialog with an opt-in checkbox (e.g. "Move to Recycle Bin").
/// Returns `Some(checked)` if confirmed, or `None` if cancelled/closed.
pub fn confirm_danger_with_checkbox(
    owner: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
    checkbox_label: &str,
    default_checked: bool,
) -> Option<bool> {
    play_warning_sound();
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .severity(DialogSeverity::Warning)
        .checkbox(checkbox_label, default_checked)
        .button(crate::ui::i18n::t("settings.btn.cancel"), false)
        .danger_button(confirm_label)
        .default_focus(0);
    show_fluent_dialog(owner, &spec, current_ui_dark_mode(), dpi)
        .filter(|r| r.button_index == 1)
        .map(|r| r.checked)
}

/// Shows a Fluent OK/Cancel dialog using the current application theme; returns true when OK is clicked.
pub fn confirm_message(owner: HWND, title: &str, message: &str) -> bool {
    confirm_message_themed(owner, title, message, current_ui_dark_mode())
}

/// Shows a Fluent OK/Cancel dialog with an explicit light/dark palette; returns true when OK is clicked.
pub fn confirm_message_themed(
    owner: HWND,
    title: &str,
    message: &str,
    is_dark: bool,
) -> bool {
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let spec = FluentDialogSpec::new(title, message)
        .button(crate::ui::i18n::t("settings.btn.cancel"), false)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    show_fluent_message(owner, &spec, is_dark, dpi) == Some(1)
}

// ============================================================================
// Shared Fluent Form Engine (M1)
// ============================================================================

/// Kind of field rendered inside a [`FluentFormSpec`].
#[derive(Debug, Clone)]
pub enum FluentFieldKind {
    Static {
        text: String,
    },
    Text {
        initial: String,
        password: bool,
        readonly: bool,
    },
    Combo {
        items: Vec<String>,
        selected: usize,
    },
    Checkbox {
        checked: bool,
    },
    List {
        items: Vec<String>,
        selected: Option<usize>,
        height_dip: i32,
    },
}

/// One labeled form field in a [`FluentFormSpec`].
#[derive(Debug, Clone)]
pub struct FluentField {
    pub id: String,
    pub label: String,
    pub kind: FluentFieldKind,
    pub enabled: bool,
}

impl FluentField {
    pub fn static_text(id: impl Into<String>, label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: FluentFieldKind::Static { text: text.into() },
            enabled: true,
        }
    }

    pub fn text(id: impl Into<String>, label: impl Into<String>, initial: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: FluentFieldKind::Text {
                initial: initial.into(),
                password: false,
                readonly: false,
            },
            enabled: true,
        }
    }

    pub fn combo(
        id: impl Into<String>,
        label: impl Into<String>,
        items: Vec<String>,
        selected: usize,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: FluentFieldKind::Combo { items, selected },
            enabled: true,
        }
    }

    pub fn checkbox(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: FluentFieldKind::Checkbox { checked },
            enabled: true,
        }
    }

    pub fn list(
        id: impl Into<String>,
        label: impl Into<String>,
        items: Vec<String>,
        selected: Option<usize>,
        height_dip: i32,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: FluentFieldKind::List {
                items,
                selected,
                height_dip: height_dip.max(60),
            },
            enabled: true,
        }
    }
}

/// Value returned for a field in [`FluentFormResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FluentFieldValue {
    Text(String),
    Index(Option<usize>),
    Bool(bool),
}

/// Declarative multi-field Fluent form dialog description.
#[derive(Debug, Clone)]
pub struct FluentFormSpec {
    pub title: String,
    pub subtitle: String,
    pub width_dip: i32,
    pub fields: Vec<FluentField>,
    pub buttons: Vec<FluentButton>,
}

impl FluentFormSpec {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: String::new(),
            width_dip: 480,
            fields: Vec::new(),
            buttons: Vec::new(),
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = subtitle.into();
        self
    }

    pub fn width_dip(mut self, width_dip: i32) -> Self {
        self.width_dip = width_dip.max(360);
        self
    }

    pub fn field(mut self, field: FluentField) -> Self {
        self.fields.push(field);
        self
    }

    pub fn button(mut self, label: impl Into<String>, primary: bool) -> Self {
        self.buttons.push(FluentButton {
            label: label.into(),
            primary,
            danger: false,
        });
        self
    }
}

/// Result returned by [`show_fluent_form`].
#[derive(Debug, Clone, Default)]
pub struct FluentFormResult {
    pub button_index: usize,
    pub values: HashMap<String, FluentFieldValue>,
}

impl FluentFormResult {
    pub fn text(&self, id: &str) -> &str {
        match self.values.get(id) {
            Some(FluentFieldValue::Text(s)) => s.as_str(),
            _ => "",
        }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        match self.values.get(id) {
            Some(FluentFieldValue::Index(i)) => *i,
            _ => None,
        }
    }

    pub fn bool(&self, id: &str) -> bool {
        match self.values.get(id) {
            Some(FluentFieldValue::Bool(b)) => *b,
            _ => false,
        }
    }
}

/// Shared RAII GDI theme resources (brushes + DPI-scaled Segoe UI fonts) for all Fluent dialogs.
pub struct FluentThemeResources {
    pub is_dark: bool,
    pub dpi: u32,
    pub canvas_color: COLORREF,
    pub surface_color: COLORREF,
    pub sunken_color: COLORREF,
    pub text_color: COLORREF,
    pub muted_color: COLORREF,
    pub accent_color: COLORREF,
    pub canvas_brush: HBRUSH,
    pub surface_brush: HBRUSH,
    pub sunken_brush: HBRUSH,
    pub accent_brush: HBRUSH,
    pub font: HFONT,
    pub bold_font: HFONT,
}

impl FluentThemeResources {
    pub fn new(is_dark: bool, dpi: u32) -> Self {
        let dpi = if dpi == 0 { 96 } else { dpi };
        let pal = if is_dark {
            theme::make_dark_palette()
        } else {
            theme::make_light_palette()
        };
        let to_cr = |c: theme::Color| -> COLORREF {
            COLORREF(
                ((c.rgb >> 16) & 0xFF) | (((c.rgb >> 8) & 0xFF) << 8) | ((c.rgb & 0xFF) << 16),
            )
        };
        let canvas_color = to_cr(pal.colors[ColorToken::Canvas as usize]);
        let surface_color = to_cr(pal.colors[ColorToken::Surface as usize]);
        let sunken_color = to_cr(pal.colors[ColorToken::SurfaceSunken as usize]);
        let text_color = to_cr(pal.colors[ColorToken::TextPrimary as usize]);
        let muted_color = to_cr(pal.colors[ColorToken::TextSecondary as usize]);
        let accent_color = to_cr(pal.colors[ColorToken::Accent as usize]);
        let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
        let surface_brush = unsafe { CreateSolidBrush(surface_color) };
        let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };
        let accent_brush = unsafe { CreateSolidBrush(accent_color) };
        let mk_font = |weight: i32| -> HFONT {
            // Probe an actually-installed CJK-capable system UI font for the active language so
            // GDI never renders `口` tofu boxes on stripped or non-CJK Windows locales.
            let family = theme::resolve_installed_ui_font();
            let fam = to_wide(family);
            let h = -(13 * dpi as i32 / 72);
            unsafe {
                CreateFontW(
                    h,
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
                    PCWSTR::from_raw(fam.as_ptr()),
                )
            }
        };
        Self {
            is_dark,
            dpi,
            canvas_color,
            surface_color,
            sunken_color,
            text_color,
            muted_color,
            accent_color,
            canvas_brush,
            surface_brush,
            sunken_brush,
            accent_brush,
            font: mk_font(FW_NORMAL.0 as i32),
            bold_font: mk_font(FW_SEMIBOLD.0 as i32),
        }
    }

    #[inline]
    pub fn px(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32) / 96
    }

    /// Standard `WM_ERASEBKGND` / `WM_CTLCOLOR*` / `WM_GETOBJECT` handling shared by all Fluent modals.
    ///
    /// # Safety
    /// `hwnd` must be a live window. For color messages, `wparam` must contain the valid device
    /// context supplied by Windows for that message.
    pub unsafe fn handle_common_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_GETOBJECT => accessibility::dialog_wm_getobject(hwnd, wparam, lparam),
            WM_ERASEBKGND => {
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                FillRect(HDC(wparam.0 as *mut _), &client, self.canvas_brush);
                Some(LRESULT(1))
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, self.canvas_color);
                SetTextColor(hdc, self.text_color);
                Some(LRESULT(self.canvas_brush.0 as isize))
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = HDC(wparam.0 as *mut _);
                SetBkColor(hdc, self.sunken_color);
                SetTextColor(hdc, self.text_color);
                Some(LRESULT(self.sunken_brush.0 as isize))
            }
            _ => None,
        }
    }
}

impl Drop for FluentThemeResources {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.canvas_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.surface_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.sunken_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.accent_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.font.0));
            let _ = DeleteObject(HGDIOBJ(self.bold_font.0));
        }
    }
}

/// Applies `DarkMode_Explorer` (or `Explorer` in light mode) to a Win32 control
/// such as `LISTBOX`, `EDIT`, or `COMBOBOX` so its scrollbar matches the Fluent theme.
pub fn apply_dark_scrollbar_theme(hwnd: HWND, is_dark: bool) {
    type SetWindowThemeFn =
        unsafe extern "system" fn(HWND, PCWSTR, PCWSTR) -> windows::core::HRESULT;
    unsafe {
        let lib = to_wide("uxtheme.dll");
        if let Ok(module) = windows::Win32::System::LibraryLoader::LoadLibraryW(PCWSTR::from_raw(lib.as_ptr())) {
            if let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(
                module,
                windows::core::PCSTR::from_raw(b"SetWindowTheme\0".as_ptr()),
            ) {
                let func: SetWindowThemeFn = std::mem::transmute(proc);
                let theme_name = to_wide(if is_dark { "DarkMode_Explorer" } else { "Explorer" });
                let _ = func(hwnd, PCWSTR::from_raw(theme_name.as_ptr()), PCWSTR::null());
            }
            let _ = windows::Win32::Foundation::FreeLibrary(module);
        }
    }
}

/// Applies Windows 11 rounded corners + dark/light Fluent caption & border attributes to any
/// Fluent modal window (Win7 SP1 safe via `query_windows_build() >= 22000` guard).
pub fn apply_fluent_window_chrome(hwnd: HWND, is_dark: bool) {
    crate::ui::main_window::update_window_dark_mode(hwnd, is_dark);
    if crate::ui::d2d_backend::query_windows_build() >= 22000 {
        unsafe {
            let pref: u32 = 2; // DWMWCP_ROUND
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(33),
                &pref as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            // Match titlebar caption & border to Fluent Canvas/BorderSubtle so dialogs never
            // display a mismatched classic Windows accent-colored caption bar.
            let caption_col: u32 = if is_dark { 0x001F_1F1F } else { 0x00F3_F3F3 };
            let border_col: u32 = if is_dark { 0x003D_3D3D } else { 0x00E1_E1E1 };
            let text_col: u32 = if is_dark { 0x00FF_FFFF } else { 0x001B_1B1B };
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(35), // DWMWA_CAPTION_COLOR
                &caption_col as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(34), // DWMWA_BORDER_COLOR
                &border_col as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(36), // DWMWA_TEXT_COLOR
                &text_col as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

/// Posts `WM_CLOSE` to the currently active shared Fluent modal host, if one exists.
///
/// Returns `true` when a modal window was found and the close was posted. Safe to call from a
/// worker thread (used by the UI self-test to close a modal it just opened, and as a shutdown
/// safety valve so a stray host window can never outlive the main loop).
pub fn post_close_to_active_modal() -> bool {
    let class_wide = to_wide(MODAL_HOST_CLASS_NAME);
    // SAFETY: the class name buffer is NUL-terminated and live for the call.
    let hwnd = unsafe { FindWindowW(PCWSTR::from_raw(class_wide.as_ptr()), None) };
    match hwnd {
        Ok(modal) if !modal.is_invalid() => {
            // SAFETY: `modal` is a live window handle returned by FindWindowW.
            let posted = unsafe { PostMessageW(modal, WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok();
            posted
        }
        _ => false,
    }
}

/// Runs a modal dialog on the single shared `SuperCopyFluentModalHost` window class.
///
/// The caller supplies a `handler` closure for custom messages (`WM_COMMAND`, `WM_DRAWITEM`,
/// `WM_APP + ...`, etc.); `WM_ERASEBKGND`, `WM_CTLCOLOR*`, `WM_GETOBJECT`, rounded corners,
/// dark-mode titlebar, parent disable/enable, DPI centering, and `IsDialogMessageW` are handled
/// once here.
pub fn run_fluent_modal<FInit, FMsg>(
    owner: HWND,
    title: &str,
    width_dip: i32,
    height_dip: i32,
    is_dark: bool,
    dpi: u32,
    init: FInit,
    on_msg: FMsg,
) where
    FInit: FnOnce(HWND, &FluentThemeResources),
    FMsg: FnMut(HWND, u32, WPARAM, LPARAM, &FluentThemeResources) -> Option<LRESULT>,
{
    run_fluent_modal_ex(owner, title, width_dip, height_dip, is_dark, dpi, false, init, on_msg);
}

/// Runs a modal dialog on the single shared `SuperCopyFluentModalHost` window class, with optional
/// resize frame (`resizable = true` adds `WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX`).
pub fn run_fluent_modal_ex<FInit, FMsg>(
    owner: HWND,
    title: &str,
    width_dip: i32,
    height_dip: i32,
    is_dark: bool,
    dpi: u32,
    resizable: bool,
    init: FInit,
    mut on_msg: FMsg,
) where
    FInit: FnOnce(HWND, &FluentThemeResources),
    FMsg: FnMut(HWND, u32, WPARAM, LPARAM, &FluentThemeResources) -> Option<LRESULT>,
{
    let theme = FluentThemeResources::new(is_dark, dpi);
    let inst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let class_wide = to_wide(MODAL_HOST_CLASS_NAME);

    struct ModalDispatch<'a> {
        theme: &'a FluentThemeResources,
        on_msg: &'a mut dyn FnMut(HWND, u32, WPARAM, LPARAM, &FluentThemeResources) -> Option<LRESULT>,
    }

    unsafe extern "system" fn modal_host_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe {
                crate::ui::ffi_safety::set_window_long_ptr(
                    hwnd,
                    GWLP_USERDATA,
                    cs.lpCreateParams as isize,
                );
            }
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            unsafe {
                crate::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ModalDispatch<'_>;
        if !ptr.is_null() {
            let dispatch = unsafe { &mut *ptr };
            if let Some(res) = (dispatch.on_msg)(hwnd, msg, wparam, lparam, dispatch.theme) {
                return res;
            }
            if let Some(res) =
                unsafe { dispatch.theme.handle_common_message(hwnd, msg, wparam, lparam) }
            {
                return res;
            }
        }
        if msg == WM_CLOSE {
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    static REG_HOST: Once = Once::new();
    REG_HOST.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(modal_host_proc),
            hInstance: inst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: HBRUSH::default(),
            lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });

    let mut dispatch = ModalDispatch {
        theme: &theme,
        on_msg: &mut on_msg,
    };

    let client_w = theme.px(width_dip);
    let client_h = theme.px(height_dip);
    let style = if resizable {
        WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN
    } else {
        WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN
    };
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    let _ = crate::ui::ffi_safety::adjust_window_rect_for_dpi(
        &mut outer, style, false, ex_style, dpi,
    );
    let win_w = outer.right - outer.left;
    let win_h = outer.bottom - outer.top;

    let mut work_rc = RECT {
        left: 0,
        top: 0,
        right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
        bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
    };
    unsafe {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        if !mon.is_invalid() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                work_rc = mi.rcWork;
            }
        }
    }

    let mut parent_rc = RECT::default();
    let (raw_x, raw_y) =
        if !owner.is_invalid() && unsafe { GetWindowRect(owner, &mut parent_rc) }.is_ok() {
            (
                (parent_rc.left + parent_rc.right - win_w) / 2,
                (parent_rc.top + parent_rc.bottom - win_h) / 2,
            )
        } else {
            (
                (work_rc.left + work_rc.right - win_w) / 2,
                (work_rc.top + work_rc.bottom - win_h) / 2,
            )
        };
    let max_x = (work_rc.right - win_w).max(work_rc.left);
    let max_y = (work_rc.bottom - win_h).max(work_rc.top);
    let x = raw_x.clamp(work_rc.left, max_x);
    let y = raw_y.clamp(work_rc.top, max_y);

    let title_wide = to_wide(title);
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR::from_raw(class_wide.as_ptr()),
            PCWSTR::from_raw(title_wide.as_ptr()),
            style,
            x,
            y,
            win_w,
            win_h,
            if owner.is_invalid() { None } else { Some(&owner) },
            None,
            inst,
            Some(&mut dispatch as *mut ModalDispatch<'_> as *const _),
        )
    }) else {
        return;
    };

    apply_fluent_window_chrome(dlg, is_dark);
    init(dlg, &theme);

    let top_owner = unsafe {
        if !owner.is_invalid() {
            let root = windows::Win32::UI::WindowsAndMessaging::GetAncestor(
                owner,
                windows::Win32::UI::WindowsAndMessaging::GA_ROOT,
            );
            if !root.is_invalid() { root } else { owner }
        } else {
            owner
        }
    };
    if !top_owner.is_invalid() {
        unsafe {
            let _ = EnableWindow(top_owner, false);
        }
    }
    unsafe {
        // Avoid `AnimateWindow(..., AW_BLEND)` on Win11 WS_CLIPCHILDREN + owner-drawn LISTBOX
        // modals (which can fault inside user32/uxtheme during WM_PRINTCLIENT); use direct ShowWindow.
        let _ = ShowWindow(dlg, SW_SHOW);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(dlg, None, true);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(dlg);
        let _ = SetForegroundWindow(dlg);
    }

    let mut msg = MSG::default();
    let mut got_quit = false;
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if ret <= 0 {
            if ret == 0 {
                got_quit = true;
            }
            break;
        }
        // The modal loop pulls from the whole thread queue, so most messages belong to the owner
        // (main) window. Only hand messages that actually target this dialog or one of its children
        // to the dialog manager: `IsDialogMessageW` is not meant to translate foreign messages and
        // USER32's dialog navigation can fault when it is asked to (0xC000041D in a wndproc
        // callback). ESC likewise only closes the dialog when the dialog has the key.
        let owns_message = msg.hwnd == dlg || unsafe { IsChild(dlg, msg.hwnd) }.as_bool();
        if owns_message
            && msg.message == WM_KEYDOWN
            && msg.wParam.0 == VK_ESCAPE.0 as usize
        {
            unsafe {
                let _ = DestroyWindow(dlg);
            }
            break;
        }
        unsafe {
            if !owns_message || !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if !unsafe { IsWindow(dlg) }.as_bool() {
            break;
        }
    }

    if !top_owner.is_invalid() {
        unsafe {
            let _ = EnableWindow(top_owner, true);
            let _ = SetActiveWindow(top_owner);
        }
    }
    unsafe {
        if IsWindow(dlg).as_bool() {
            windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                dlg,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                0,
            );
            let _ = DestroyWindow(dlg);
        }
        if got_quit {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
        }
    }
}

/// Shows a declarative multi-field Fluent form dialog using the shared modal host.
pub fn show_fluent_form(
    owner: HWND,
    spec: &FluentFormSpec,
    is_dark: bool,
    dpi: u32,
) -> Option<FluentFormResult> {
    if spec.buttons.is_empty() {
        return None;
    }
    let dpi = if dpi == 0 { 96 } else { dpi };

    // Calculate total vertical height in DIPs deterministically from the field list.
    let mut y_dip = 18;
    if !spec.subtitle.is_empty() {
        y_dip += 28;
    }
    for field in &spec.fields {
        match &field.kind {
            FluentFieldKind::Static { .. } => y_dip += 26,
            FluentFieldKind::Text { .. } => y_dip += 54,
            FluentFieldKind::Combo { .. } => y_dip += 54,
            FluentFieldKind::Checkbox { .. } => y_dip += 30,
            FluentFieldKind::List { height_dip, .. } => {
                let label_h_dip = if field.label.chars().count() > 26 { 42 } else { 22 };
                y_dip += label_h_dip + 8 + *height_dip + 12;
            }
        }
    }
    y_dip += 14 + 32 + 18; // gap + buttons + bottom margin

    let field_hwnds: std::cell::RefCell<Vec<(String, FluentFieldKind, HWND)>> =
        std::cell::RefCell::new(Vec::new());
    let mut clicked_button: Option<usize> = None;
    let mut captured_values: HashMap<String, FluentFieldValue> = HashMap::new();
    let buttons = spec.buttons.clone();

    let capture_all = |fields: &[(String, FluentFieldKind, HWND)]| -> HashMap<String, FluentFieldValue> {
        let mut map = HashMap::new();
        for (id, kind, h) in fields {
            match kind {
                FluentFieldKind::Static { .. } => {
                    map.insert(id.clone(), FluentFieldValue::Text(window_text(*h)));
                }
                FluentFieldKind::Text { .. } => {
                    map.insert(id.clone(), FluentFieldValue::Text(window_text(*h)));
                }
                FluentFieldKind::Combo { .. } => {
                    let sel = unsafe { SendMessageW(*h, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                    map.insert(
                        id.clone(),
                        FluentFieldValue::Index(if sel >= 0 { Some(sel as usize) } else { None }),
                    );
                }
                FluentFieldKind::Checkbox { .. } => {
                    let st = unsafe { SendMessageW(*h, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 as u32 };
                    map.insert(id.clone(), FluentFieldValue::Bool(st == BST_CHECKED.0));
                }
                FluentFieldKind::List { .. } => {
                    let sel = unsafe { SendMessageW(*h, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                    map.insert(
                        id.clone(),
                        FluentFieldValue::Index(if sel >= 0 { Some(sel as usize) } else { None }),
                    );
                }
            }
        }
        map
    };

    run_fluent_modal(
        owner,
        &spec.title,
        spec.width_dip,
        y_dip,
        is_dark,
        dpi,
        |dlg, theme| {
            let inst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
            let pad = 20;
            let content_w = spec.width_dip - pad * 2;
            let mut cur_y = 18;

            if !spec.subtitle.is_empty() {
                let cls = to_wide("STATIC");
                let txt = to_wide(&spec.subtitle);
                if let Ok(h) = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR::from_raw(cls.as_ptr()),
                        PCWSTR::from_raw(txt.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        theme.px(pad),
                        theme.px(cur_y),
                        theme.px(content_w),
                        theme.px(22),
                        Some(&dlg),
                        None,
                        inst,
                        None,
                    )
                } {
                    unsafe {
                        let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.bold_font.0 as usize), LPARAM(1));
                    }
                }
                cur_y += 28;
            }

            let mut first_focus = HWND::default();
            for (idx, field) in spec.fields.iter().enumerate() {
                let ctrl_id = ID_FIRST_FIELD + idx as i32;
                let cls_static = to_wide("STATIC");
                match &field.kind {
                    FluentFieldKind::Static { text } => {
                        let full = if field.label.is_empty() {
                            text.clone()
                        } else {
                            format!("{}: {}", field.label, text)
                        };
                        let txt = to_wide(&full);
                        if let Ok(h) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls_static.as_ptr()),
                                PCWSTR::from_raw(txt.as_ptr()),
                                WS_CHILD | WS_VISIBLE,
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(22),
                                Some(&dlg),
                                Some(&HMENU(ctrl_id as usize as *mut _)),
                                inst,
                                None,
                            )
                        } {
                            apply_dark_scrollbar_theme(h, theme.is_dark);
                            unsafe {
                                let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                            }
                            accessibility::label_control(h, &field.label, "");
                            field_hwnds.borrow_mut().push((field.id.clone(), field.kind.clone(), h));
                        }
                        cur_y += 26;
                    }
                    FluentFieldKind::Text {
                        initial,
                        password,
                        readonly,
                    } => {
                        let lbl = to_wide(&field.label);
                        if let Ok(lh) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls_static.as_ptr()),
                                PCWSTR::from_raw(lbl.as_ptr()),
                                WS_CHILD | WS_VISIBLE,
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(18),
                                Some(&dlg),
                                None,
                                inst,
                                None,
                            )
                        } {
                            unsafe {
                                let _ = SendMessageW(lh, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                            }
                        }
                        cur_y += 20;
                        let cls = to_wide("EDIT");
                        let init_w = to_wide(initial);
                        let mut style = WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | (ES_AUTOHSCROLL as u32);
                        if *password {
                            style |= ES_PASSWORD as u32;
                        }
                        if *readonly {
                            style |= ES_READONLY as u32;
                        }
                        if let Ok(h) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls.as_ptr()),
                                PCWSTR::from_raw(init_w.as_ptr()),
                                WINDOW_STYLE(style),
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(26),
                                Some(&dlg),
                                Some(&HMENU(ctrl_id as usize as *mut _)),
                                inst,
                                None,
                            )
                        } {
                            apply_dark_scrollbar_theme(h, theme.is_dark);
                            unsafe {
                                let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                                if !field.enabled {
                                    let _ = EnableWindow(h, false);
                                }
                            }
                            accessibility::label_control(h, &field.label, "");
                            if first_focus.is_invalid() && field.enabled && !*readonly {
                                first_focus = h;
                            }
                            field_hwnds.borrow_mut().push((field.id.clone(), field.kind.clone(), h));
                        }
                        cur_y += 34;
                    }
                    FluentFieldKind::Combo { items, selected } => {
                        let lbl = to_wide(&field.label);
                        if let Ok(lh) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls_static.as_ptr()),
                                PCWSTR::from_raw(lbl.as_ptr()),
                                WS_CHILD | WS_VISIBLE,
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(18),
                                Some(&dlg),
                                None,
                                inst,
                                None,
                            )
                        } {
                            unsafe {
                                let _ = SendMessageW(lh, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                            }
                        }
                        cur_y += 20;
                        let cls = to_wide("COMBOBOX");
                        let empty = to_wide("");
                        if let Ok(h) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls.as_ptr()),
                                PCWSTR::from_raw(empty.as_ptr()),
                                WINDOW_STYLE(
                                    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWNLIST as u32),
                                ),
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(200),
                                Some(&dlg),
                                Some(&HMENU(ctrl_id as usize as *mut _)),
                                inst,
                                None,
                            )
                        } {
                            apply_dark_scrollbar_theme(h, theme.is_dark);
                            unsafe {
                                let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                                for item in items {
                                    let iw = to_wide(item);
                                    let _ = SendMessageW(h, CB_ADDSTRING, WPARAM(0), LPARAM(iw.as_ptr() as isize));
                                }
                                if !items.is_empty() {
                                    let _ = SendMessageW(h, CB_SETCURSEL, WPARAM((*selected).min(items.len() - 1)), LPARAM(0));
                                }
                                if !field.enabled {
                                    let _ = EnableWindow(h, false);
                                }
                            }
                            accessibility::label_control(h, &field.label, "");
                            if first_focus.is_invalid() && field.enabled {
                                first_focus = h;
                            }
                            field_hwnds.borrow_mut().push((field.id.clone(), field.kind.clone(), h));
                        }
                        cur_y += 34;
                    }
                    FluentFieldKind::Checkbox { checked } => {
                        let cls = to_wide("BUTTON");
                        let lbl = to_wide(&field.label);
                        if let Ok(h) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls.as_ptr()),
                                PCWSTR::from_raw(lbl.as_ptr()),
                                WINDOW_STYLE(
                                    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_AUTOCHECKBOX as u32),
                                ),
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(24),
                                Some(&dlg),
                                Some(&HMENU(ctrl_id as usize as *mut _)),
                                inst,
                                None,
                            )
                        } {
                            apply_dark_scrollbar_theme(h, theme.is_dark);
                            unsafe {
                                let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                                let _ = SendMessageW(
                                    h,
                                    BM_SETCHECK,
                                    WPARAM(if *checked { BST_CHECKED.0 as usize } else { BST_UNCHECKED.0 as usize }),
                                    LPARAM(0),
                                );
                                if !field.enabled {
                                    let _ = EnableWindow(h, false);
                                }
                            }
                            accessibility::label_control(h, &field.label, "");
                            if first_focus.is_invalid() && field.enabled {
                                first_focus = h;
                            }
                            field_hwnds.borrow_mut().push((field.id.clone(), field.kind.clone(), h));
                        }
                        cur_y += 30;
                    }
                    FluentFieldKind::List {
                        items,
                        selected,
                        height_dip,
                    } => {
                        let lbl = to_wide(&field.label);
                        // Allow 2 lines of wrapped subtitle text so long zh-TW / German prompts
                        // (e.g. SMB share picker header) never clip mid-sentence.
                        let label_h_dip = if field.label.chars().count() > 26 { 42 } else { 22 };
                        if let Ok(lh) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls_static.as_ptr()),
                                PCWSTR::from_raw(lbl.as_ptr()),
                                WS_CHILD | WS_VISIBLE,
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(label_h_dip),
                                Some(&dlg),
                                None,
                                inst,
                                None,
                            )
                        } {
                            unsafe {
                                let _ = SendMessageW(lh, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                            }
                        }
                        cur_y += label_h_dip + 8;
                        let cls = to_wide("LISTBOX");
                        let empty = to_wide("");
                        if let Ok(h) = unsafe {
                            CreateWindowExW(
                                WINDOW_EX_STYLE(0),
                                PCWSTR::from_raw(cls.as_ptr()),
                                PCWSTR::from_raw(empty.as_ptr()),
                                WINDOW_STYLE(
                                    WS_CHILD.0
                                        | WS_VISIBLE.0
                                        | WS_VSCROLL.0
                                        | WS_TABSTOP.0
                                        | (LBS_NOTIFY as u32)
                                        | (LBS_OWNERDRAWFIXED as u32)
                                        | (LBS_HASSTRINGS as u32),
                                ),
                                theme.px(pad),
                                theme.px(cur_y),
                                theme.px(content_w),
                                theme.px(*height_dip),
                                Some(&dlg),
                                Some(&HMENU(ctrl_id as usize as *mut _)),
                                inst,
                                None,
                            )
                        } {
                            apply_dark_scrollbar_theme(h, theme.is_dark);
                            unsafe {
                                let _ = SendMessageW(h, WM_SETFONT, WPARAM(theme.font.0 as usize), LPARAM(1));
                                for item in items {
                                    let iw = to_wide(item);
                                    let _ = SendMessageW(h, LB_ADDSTRING, WPARAM(0), LPARAM(iw.as_ptr() as isize));
                                }
                                if let Some(sel) = *selected {
                                    if sel < items.len() {
                                        let _ = SendMessageW(h, LB_SETCURSEL, WPARAM(sel), LPARAM(0));
                                    }
                                }
                                if !field.enabled {
                                    let _ = EnableWindow(h, false);
                                }
                            }
                            accessibility::label_control(h, &field.label, "");
                            if first_focus.is_invalid() && field.enabled {
                                first_focus = h;
                            }
                            field_hwnds.borrow_mut().push((field.id.clone(), field.kind.clone(), h));
                        }
                        cur_y += *height_dip + 10;
                    }
                }
            }

            // Footer buttons aligned right.
            let btn_y = cur_y + 14;
            let btn_w = 104;
            let btn_gap = 10;
            let mut right_x = spec.width_dip - pad;
            let cls_btn = to_wide("BUTTON");
            for (idx, btn) in buttons.iter().enumerate().rev() {
                let x_dip = right_x - btn_w;
                let lbl = to_wide(&btn.label);
                if let Ok(bh) = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR::from_raw(cls_btn.as_ptr()),
                        PCWSTR::from_raw(lbl.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | (BS_OWNERDRAW as u32)),
                        theme.px(x_dip),
                        theme.px(btn_y),
                        theme.px(btn_w),
                        theme.px(32),
                        Some(&dlg),
                        Some(&HMENU((ID_FIRST_BUTTON + idx as i32) as usize as *mut _)),
                        inst,
                        None,
                    )
                } {
                    accessibility::label_control(bh, &btn.label, "");
                    if first_focus.is_invalid() && btn.primary {
                        first_focus = bh;
                    }
                }
                right_x = x_dip - btn_gap;
            }
            if !first_focus.is_invalid() {
                unsafe {
                    let _ = SetFocus(first_focus);
                }
            }
        },
        |dlg, msg, wparam, lparam, theme| match msg {
            WM_MEASUREITEM => {
                let mis = unsafe { &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT) };
                if mis.CtlType == windows::Win32::UI::Controls::ODT_LISTBOX {
                    mis.itemHeight = theme.px(32).max(24) as u32;
                    return Some(LRESULT(1));
                }
                None
            }
            WM_DRAWITEM => {
                let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                if dis.CtlType == windows::Win32::UI::Controls::ODT_LISTBOX {
                    let hdc = dis.hDC;
                    let rc = dis.rcItem;
                    let selected = (dis.itemState.0 & 0x0001) != 0;
                    let item_text = if dis.itemID != u32::MAX {
                        let len = unsafe {
                            SendMessageW(
                                dis.hwndItem,
                                LB_GETTEXTLEN,
                                WPARAM(dis.itemID as usize),
                                LPARAM(0),
                            )
                            .0
                        };
                        if len > 0 && len < 1024 {
                            let mut buf = vec![0u16; len as usize + 1];
                            let n = unsafe {
                                SendMessageW(
                                    dis.hwndItem,
                                    LB_GETTEXT,
                                    WPARAM(dis.itemID as usize),
                                    LPARAM(buf.as_mut_ptr() as isize),
                                )
                                .0
                                .max(0) as usize
                            };
                            String::from_utf16_lossy(&buf[..n])
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };
                    let d2d_ok = crate::ui::dark_controls::with_d2d_dc(hdc, &rc, |rt, wf| unsafe {
                        let w = (rc.right - rc.left).max(1) as f32;
                        let h = (rc.bottom - rc.top).max(1) as f32;
                        let bg = crate::ui::dark_controls::d2d_color_from_colorref(theme.sunken_color);
                        rt.Clear(Some(&bg));
                        if dis.itemID != u32::MAX {
                            if selected {
                                let pad_x = theme.px(4) as f32;
                                let pad_y = theme.px(2) as f32;
                                let pill = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                                    left: pad_x,
                                    top: pad_y,
                                    right: (w - pad_x).max(pad_x + 4.0),
                                    bottom: (h - pad_y).max(pad_y + 4.0),
                                };
                                crate::ui::dark_controls::d2d_fill_rounded_rect(
                                    rt,
                                    pill,
                                    6.0,
                                    theme.accent_color,
                                    None,
                                );
                            }
                            if !item_text.is_empty() {
                                let pad = theme.px(12) as f32;
                                let trc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                                    left: pad,
                                    top: 0.0,
                                    right: (w - pad).max(pad + 4.0),
                                    bottom: h,
                                };
                                crate::ui::dark_controls::d2d_draw_text_with_font(
                                    rt,
                                    wf,
                                    &item_text,
                                    trc,
                                    theme.font,
                                    (h * 0.46).max(13.0),
                                    selected,
                                    false,
                                    if selected { COLORREF(0x00FF_FFFF) } else { theme.text_color },
                                );
                            }
                        }
                    });
                    if d2d_ok {
                        return Some(LRESULT(1));
                    }
                    unsafe {
                        FillRect(hdc, &rc, theme.sunken_brush);
                        if dis.itemID != u32::MAX {
                            if selected {
                                let pen = windows::Win32::Graphics::Gdi::CreatePen(
                                    windows::Win32::Graphics::Gdi::PS_SOLID,
                                    1,
                                    theme.accent_color,
                                );
                                let op = windows::Win32::Graphics::Gdi::SelectObject(hdc, HGDIOBJ(pen.0));
                                let ob = windows::Win32::Graphics::Gdi::SelectObject(hdc, HGDIOBJ(theme.accent_brush.0));
                                let pad_x = theme.px(4);
                                let pad_y = theme.px(2);
                                let rad = theme.px(6);
                                let _ = windows::Win32::Graphics::Gdi::RoundRect(
                                    hdc,
                                    rc.left + pad_x,
                                    rc.top + pad_y,
                                    rc.right - pad_x,
                                    rc.bottom - pad_y,
                                    rad,
                                    rad,
                                );
                                windows::Win32::Graphics::Gdi::SelectObject(hdc, op);
                                windows::Win32::Graphics::Gdi::SelectObject(hdc, ob);
                                let _ = DeleteObject(HGDIOBJ(pen.0));
                            }
                            let len = SendMessageW(dis.hwndItem, LB_GETTEXTLEN, WPARAM(dis.itemID as usize), LPARAM(0)).0;
                            if len > 0 && len < 1024 {
                                let mut buf = vec![0u16; len as usize + 1];
                                let n = SendMessageW(
                                    dis.hwndItem,
                                    LB_GETTEXT,
                                    WPARAM(dis.itemID as usize),
                                    LPARAM(buf.as_mut_ptr() as isize),
                                )
                                .0
                                .max(0) as usize;
                                let old_f = windows::Win32::Graphics::Gdi::SelectObject(
                                    hdc,
                                    HGDIOBJ(if selected { theme.bold_font.0 } else { theme.font.0 }),
                                );
                                SetBkMode(hdc, TRANSPARENT);
                                SetTextColor(
                                    hdc,
                                    if selected {
                                        COLORREF(0x00FF_FFFF)
                                    } else {
                                        theme.text_color
                                    },
                                );
                                let mut trc = RECT {
                                    left: rc.left + theme.px(12),
                                    top: rc.top,
                                    right: rc.right - theme.px(12),
                                    bottom: rc.bottom,
                                };
                                let _ = windows::Win32::Graphics::Gdi::DrawTextW(
                                    hdc,
                                    &mut buf[..n],
                                    &mut trc,
                                    windows::Win32::Graphics::Gdi::DT_LEFT
                                        | windows::Win32::Graphics::Gdi::DT_VCENTER
                                        | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                                        | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS,
                                );
                                windows::Win32::Graphics::Gdi::SelectObject(hdc, old_f);
                            }
                        }
                    }
                    return Some(LRESULT(1));
                }
                let index = dis.CtlID as i32 - ID_FIRST_BUTTON;
                if index >= 0 && (index as usize) < buttons.len() {
                    let button = &buttons[index as usize];
                    let pressed = (dis.itemState.0 & 0x0001) != 0;
                    let disabled = (dis.itemState.0 & 0x0004) != 0;
                    draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        &button.label,
                        button.primary,
                        pressed,
                        disabled,
                        theme.is_dark,
                        if button.primary { theme.bold_font } else { theme.font },
                    );
                    return Some(LRESULT(1));
                }
                None
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                // Double-clicking a list item confirms the primary button immediately
                // (strictly guarded to List controls so EDIT/COMBO/BUTTON notifications with code 2
                // never accidentally close the dialog).
                let is_list_ctrl = code == LBN_DBLCLK
                    && field_hwnds.borrow().iter().any(|(_, kind, h)| {
                        matches!(kind, FluentFieldKind::List { .. })
                            && h.0 as isize == lparam.0
                    });
                if is_list_ctrl {
                    let primary_idx = buttons
                        .iter()
                        .position(|b| b.primary)
                        .unwrap_or_else(|| buttons.len().saturating_sub(1));
                    clicked_button = Some(primary_idx);
                    captured_values = capture_all(&field_hwnds.borrow());
                    let _ = unsafe { DestroyWindow(dlg) };
                    return Some(LRESULT(0));
                }
                let index = id - ID_FIRST_BUTTON;
                if index >= 0 && (index as usize) < buttons.len() {
                    clicked_button = Some(index as usize);
                    captured_values = capture_all(&field_hwnds.borrow());
                    let _ = unsafe { DestroyWindow(dlg) };
                    return Some(LRESULT(0));
                }
                None
            }
            _ => None,
        },
    );

    clicked_button.map(|button_index| FluentFormResult {
        button_index,
        values: captured_values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_spec_keeps_button_order_and_primary_flag() {
        let spec = FluentDialogSpec::new("Title", "Line one\nLine two")
            .input("initial")
            .button("Cancel", false)
            .button("OK", true);
        assert_eq!(spec.title, "Title");
        assert_eq!(spec.message, "Line one\nLine two");
        assert_eq!(spec.input.as_ref().unwrap().initial, "initial");
        assert_eq!(spec.buttons.len(), 2);
        assert_eq!(spec.buttons[0].label, "Cancel");
        assert!(!spec.buttons[0].primary);
        assert!(spec.buttons[1].primary);
    }

    #[test]
    fn ui_dark_mode_flag_updates_for_light_and_dark_themes() {
        set_ui_dark_mode(false);
        assert!(!current_ui_dark_mode());
        set_ui_dark_mode(true);
        assert!(current_ui_dark_mode());
    }

    #[test]
    fn form_spec_builds_typed_fields_and_result_helpers() {
        let spec = FluentFormSpec::new("Quick Form")
            .subtitle("Configure options")
            .width_dip(520)
            .field(FluentField::text("host", "Host", "nas.local"))
            .field(FluentField::combo("proto", "Protocol", vec!["SMB".into(), "FTP".into()], 0))
            .field(FluentField::checkbox("save", "Save", true))
            .field(FluentField::list("hosts", "Discovered", vec!["192.168.1.10".into()], Some(0), 100))
            .button("Cancel", false)
            .button("OK", true);
        assert_eq!(spec.fields.len(), 4);
        assert_eq!(spec.buttons.len(), 2);

        let mut values = HashMap::new();
        values.insert("host".into(), FluentFieldValue::Text("10.0.0.5".into()));
        values.insert("proto".into(), FluentFieldValue::Index(Some(1)));
        values.insert("save".into(), FluentFieldValue::Bool(true));
        let res = FluentFormResult { button_index: 1, values };
        assert_eq!(res.text("host"), "10.0.0.5");
        assert_eq!(res.index("proto"), Some(1));
        assert!(res.bool("save"));
    }

    #[test]
    fn resolve_default_focus_protects_destructive_dialogs() {
        let normal = FluentDialogSpec::new("Info", "Done")
            .button("Cancel", false)
            .button("OK", true);
        assert_eq!(resolve_default_focus(&normal), Some(1));

        let danger = FluentDialogSpec::new("Delete", "Remove files?")
            .severity(DialogSeverity::Warning)
            .button("Cancel", false)
            .danger_button("Delete")
            .default_focus(0)
            .checkbox("Move to Recycle Bin", true)
            .copy_button(true)
            .scrollable(true);
        assert_eq!(resolve_default_focus(&danger), Some(0));
        assert!(danger.buttons[1].danger);
        assert_eq!(danger.checkbox.as_ref().unwrap().1, true);
        assert!(danger.copy_button);
        assert!(danger.scrollable);

        let clamped = FluentDialogSpec::new("Edge", "Clamp")
            .button("Only", true)
            .default_focus(99);
        assert_eq!(resolve_default_focus(&clamped), Some(0));
    }
}
