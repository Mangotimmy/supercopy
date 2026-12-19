//! Native Win32 + Direct2D FTP Site Manager and Remote Directory Browser Dialog.
//!
//! Synchronized with SuperCopy's Fluent light/dark theme, DWM immersive title bar,
//! Segoe UI typography, and anti-clipping geometry.

#![allow(non_snake_case, dead_code)]

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, InvalidateRect, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetWindowTextLengthW, GetWindowTextW, MoveWindow, SendMessageW, SetWindowTextW, ShowWindow,
    BS_OWNERDRAW, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE,
    EN_CHANGE, ES_AUTOHSCROLL, ES_PASSWORD, HMENU, LBN_SELCHANGE, LBS_NOTIFY, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, MINMAXINFO, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_GETOBJECT, WM_NCDESTROY, WM_SIZE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VSCROLL, WS_VISIBLE,
};

const SS_NOTIFY: u32 = 0x0100;
const EM_SETPASSWORDCHAR_MSG: u32 = 0x00CC;

use crate::core::path_utils::to_wide;
use crate::core::remote::credentials::{
    decrypt_password, encrypt_password, load_sites, save_sites, FtpSite,
};
use crate::core::remote::ftp::FtpClient;
use crate::ui::i18n::t;
use crate::ui::theme::{self, draw_fluent_button, Color, ColorToken};

const ID_SITE_LIST: i32 = 2001;
const ID_EDIT_NAME: i32 = 2002;
const ID_EDIT_HOST: i32 = 2003;
const ID_EDIT_PORT: i32 = 2004;
const ID_EDIT_USER: i32 = 2005;
const ID_EDIT_PASS: i32 = 2006;
const ID_EDIT_PATH: i32 = 2007;
const ID_CHK_PASSIVE: i32 = 2008;
const ID_BTN_NEW: i32 = 2011;
const ID_BTN_SAVE: i32 = 2012;
const ID_BTN_DELETE: i32 = 2013;
const ID_BTN_CONNECT: i32 = 2014;
const ID_BTN_MOUNT: i32 = 2015;
const ID_BTN_CLOSE: i32 = 2016;
const ID_COMBO_PROTOCOL: i32 = 2017;
const ID_CHK_UNTRUSTED_SSL: i32 = 2018;
const ID_CHK_ANONYMOUS: i32 = 2019;
const ID_LBL_PASSIVE: i32 = 2021;
const ID_LBL_UNTRUSTED: i32 = 2023;
const ID_LBL_ANONYMOUS: i32 = 2024;
const ID_BTN_ADVANCED: i32 = 2027;
const ID_BTN_PASS_EYE: i32 = 2028;
const ID_CTX_USE_TARGET: usize = 2104;
const ID_CTX_COPY_URL: usize = 2105;
const ID_CTX_DELETE_REMOTE: usize = 2106;
const ID_CTX_REFRESH: usize = 2107;

const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;
/// `STN_CLICKED` for a `SS_NOTIFY` static and `BN_CLICKED` for a checkbox are both 0. The label
/// handlers must check it: `EnableWindow` on a notifying static also arrives as `WM_COMMAND`
/// (`STN_ENABLE`/`STN_DISABLE`), and treating that as a click toggled the paired checkbox —
/// selecting a saved SFTP site disabled the FTP-only labels and flipped "anonymous login" on,
/// replacing the site's real user name with `anonymous`.
const CLICKED_NOTIFICATION: u16 = 0;

fn parent_remote_path(current: &str) -> String {
    let trimmed = current.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => format!("{}/", &trimmed[..idx]),
    }
}

fn child_remote_path(current: &str, name: &str, is_dir: bool) -> String {
    if name == ".." {
        return parent_remote_path(current);
    }
    let base = current.trim().trim_end_matches('/');
    let joined = if base.is_empty() {
        format!("/{}", name.trim_start_matches('/'))
    } else {
        format!("{}/{}", base, name.trim_start_matches('/'))
    };
    if is_dir && !joined.ends_with('/') {
        format!("{}/", joined)
    } else {
        joined
    }
}

fn to_color_ref(color: Color) -> COLORREF {
    COLORREF(
        (((color.rgb >> 16) & 0xFF) as u32)
            | (((color.rgb >> 8) & 0xFF) as u32) << 8
            | ((color.rgb & 0xFF) as u32) << 16,
    )
}

fn create_font(dpi: u32, size_dip: i32, weight: i32) -> HFONT {
    // size_dip is in device-independent pixels (96 dpi), matching the control layout units.
    let height = -(size_dip * dpi as i32 / 96);
    let name = to_wide(crate::ui::theme::resolve_installed_ui_font());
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
            PCWSTR::from_raw(name.as_ptr()),
        )
    }
}

struct FtpDialogState {
    sites: Vec<FtpSite>,
    selected_site_idx: i32,
    /// Advanced (WinSCP-style) settings edited for the site currently being composed.
    /// Kept here so "Save site" always persists every field, including for a brand-new site.
    draft_site: FtpSite,
    pub selected_url: Option<String>,
    pub chosen_as_dest: bool,
    default_as_dest: bool,
    passive_checked: bool,
    untrusted_checked: bool,
    anonymous_checked: bool,
    show_password: bool,
    port_manually_edited: bool,
    suppress_port_track: bool,
    is_dark: bool,
    dpi: u32,
    hwnd: HWND,
    lbl_saved_sites: HWND,
    site_list: HWND,
    btn_new: HWND,
    btn_delete: HWND,
    lbl_site_name: HWND,
    name_edit: HWND,
    lbl_protocol: HWND,
    protocol_combo: HWND,
    lbl_host: HWND,
    host_edit: HWND,
    lbl_port: HWND,
    port_edit: HWND,
    lbl_user: HWND,
    user_edit: HWND,
    lbl_pass: HWND,
    pass_edit: HWND,
    btn_pass_eye: HWND,
    lbl_path: HWND,
    path_edit: HWND,
    passive_chk: HWND,
    lbl_passive: HWND,
    untrusted_ssl_chk: HWND,
    lbl_untrusted: HWND,
    anonymous_chk: HWND,
    lbl_anonymous: HWND,
    btn_save: HWND,
    btn_connect: HWND,
    btn_mount: HWND,
    status_label: HWND,
    btn_close: HWND,
    btn_advanced: HWND,
    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    sunken_brush: HBRUSH,
    accent_brush: HBRUSH,
    font: HFONT,
    bold_font: HFONT,
    canvas_color: COLORREF,
    sunken_color: COLORREF,
    text_primary: COLORREF,
    accent_color: COLORREF,
}

/// Displays the FTP Site Manager / Remote Browser dialog modally.
pub fn show_ftp_dialog(parent: HWND, is_dark: bool, parent_dpi: u32) -> Option<String> {
    show_ftp_dialog_ex(parent, is_dark, parent_dpi, false).map(|(url, _)| url)
}

/// Displays the FTP Site Manager / Remote Browser dialog modally, returning `(url, use_as_destination)`.
pub fn show_ftp_dialog_ex(
    parent: HWND,
    is_dark: bool,
    parent_dpi: u32,
    default_as_dest: bool,
) -> Option<(String, bool)> {
    let sites = load_sites();
    let dpi = if parent_dpi != 0 { parent_dpi } else { 96 };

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
    let accent_brush = unsafe { CreateSolidBrush(accent_color) };

    let font = create_font(dpi, 13, FW_NORMAL.0 as i32);
    let bold_font = create_font(dpi, 13, FW_SEMIBOLD.0 as i32);

    let mut state = Box::new(FtpDialogState {
        sites,
        selected_site_idx: -1,
        draft_site: FtpSite::default(),
        selected_url: None,
        chosen_as_dest: default_as_dest,
        default_as_dest,
        passive_checked: true,
        untrusted_checked: false,
        anonymous_checked: false,
        show_password: false,
        port_manually_edited: false,
        suppress_port_track: false,
        is_dark,
        dpi,
        hwnd: HWND::default(),
        lbl_saved_sites: HWND::default(),
        site_list: HWND::default(),
        btn_new: HWND::default(),
        btn_delete: HWND::default(),
        lbl_site_name: HWND::default(),
        name_edit: HWND::default(),
        lbl_protocol: HWND::default(),
        protocol_combo: HWND::default(),
        lbl_host: HWND::default(),
        host_edit: HWND::default(),
        lbl_port: HWND::default(),
        port_edit: HWND::default(),
        lbl_user: HWND::default(),
        user_edit: HWND::default(),
        lbl_pass: HWND::default(),
        pass_edit: HWND::default(),
        btn_pass_eye: HWND::default(),
        lbl_path: HWND::default(),
        path_edit: HWND::default(),
        passive_chk: HWND::default(),
        lbl_passive: HWND::default(),
        untrusted_ssl_chk: HWND::default(),
        lbl_untrusted: HWND::default(),
        anonymous_chk: HWND::default(),
        lbl_anonymous: HWND::default(),
        btn_save: HWND::default(),
        btn_connect: HWND::default(),
        btn_mount: HWND::default(),
        status_label: HWND::default(),
        btn_close: HWND::default(),
        btn_advanced: HWND::default(),
        canvas_brush,
        surface_brush,
        sunken_brush,
        accent_brush,
        font,
        bold_font,
        canvas_color,
        sunken_color,
        text_primary,
        accent_color,
    });

    let _backdrop = crate::ui::dark_controls::show_modal_backdrop(parent, is_dark);
    let state_ptr = &mut *state as *mut FtpDialogState;
    crate::ui::fluent_dialog::run_fluent_modal_ex(
        parent,
        t("ftp.title"),
        820,
        420,
        is_dark,
        dpi,
        true,
        |hwnd, _theme| unsafe {
            (*state_ptr).hwnd = hwnd;
            init_controls(&mut *state_ptr);
        },
        |hwnd, msg, wparam, lparam, _theme| {
            if msg == WM_GETOBJECT {
                return None;
            }
            Some(unsafe { handle_ftp_dlg_msg(state_ptr, hwnd, msg, wparam, lparam) })
        },
    );

    let chosen_as_dest = state.chosen_as_dest;
    state.selected_url.map(|url| (url, chosen_as_dest))
}

unsafe fn init_controls(state: &mut FtpDialogState) {
    let dpi = state.dpi;
    let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
        .unwrap_or_default();
    let hwnd_parent = state.hwnd;

    let create_ctrl = |class_name: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| -> HWND {
        let w_class = to_wide(class_name);
        let w_text = to_wide(text);
        let ctrl = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(w_class.as_ptr()),
            PCWSTR::from_raw(w_text.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
            px(x),
            px(y),
            px(w),
            px(h),
            Some(&hwnd_parent),
            Some(&HMENU(id as usize as *mut core::ffi::c_void)),
            inst,
            None,
        );
        let hwnd = ctrl.unwrap_or_default();
        let font_to_use = if class_name == "STATIC" && y < 30 { state.bold_font } else { state.font };
        SendMessageW(hwnd, windows::Win32::UI::WindowsAndMessaging::WM_SETFONT, WPARAM(font_to_use.0 as usize), LPARAM(1));
        hwnd
    };

    // Left column: Saved Sites
    state.lbl_saved_sites = create_ctrl("STATIC", t("ftp.saved_sites"), 0, 16, 12, 220, 20, 0);
    state.site_list = create_ctrl(
        "LISTBOX",
        "",
        WS_BORDER.0 | WS_VSCROLL.0 | WS_TABSTOP.0 | (LBS_NOTIFY as u32),
        16,
        36,
        220,
        420,
        ID_SITE_LIST,
    );
    state.btn_new = create_ctrl("BUTTON", t("ftp.btn.new"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 16, 466, 105, 32, ID_BTN_NEW);
    state.btn_delete = create_ctrl("BUTTON", t("ftp.btn.delete"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 130, 466, 106, 32, ID_BTN_DELETE);

    // Right column: Connection settings
    state.lbl_site_name = create_ctrl("STATIC", t("ftp.site_name"), 0, 256, 12, 180, 20, 0);
    state.name_edit = create_ctrl("EDIT", "", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 256, 34, 210, 24, ID_EDIT_NAME);

    state.lbl_protocol = create_ctrl("STATIC", t("ftp.label.protocol"), 0, 476, 12, 180, 20, 0);
    state.protocol_combo = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | crate::ui::dark_controls::combo_owner_draw_bits(),
        476,
        34,
        280,
        200,
        ID_COMBO_PROTOCOL,
    );
    crate::ui::dark_controls::disable_theming(state.protocol_combo);
    crate::ui::dark_controls::set_combo_item_height(state.protocol_combo, (22 * state.dpi as i32) / 96);
    crate::ui::dark_controls::subclass_dark_combo(state.protocol_combo, state.is_dark);

    let protocols: [&str; 7] = std::array::from_fn(|i| {
        crate::ui::remote_protocol_ui::protocol_label(
            crate::ui::remote_protocol_ui::index_to_protocol(i),
        )
    });
    for label in protocols {
        let wide = to_wide(label);
        SendMessageW(state.protocol_combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
    }
    SendMessageW(state.protocol_combo, CB_SETCURSEL, WPARAM(0), LPARAM(0));

    state.lbl_host = create_ctrl("STATIC", t("ftp.host"), 0, 256, 64, 120, 20, 0);
    state.host_edit = create_ctrl("EDIT", "", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 256, 86, 260, 24, ID_EDIT_HOST);

    state.lbl_port = create_ctrl("STATIC", t("ftp.port"), 0, 526, 64, 60, 20, 0);
    state.port_edit = create_ctrl("EDIT", "21", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 526, 86, 70, 24, ID_EDIT_PORT);

    state.btn_advanced = create_ctrl("BUTTON", crate::ui::i18n::tf("ftp.btn.advanced"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 606, 85, 116, 26, ID_BTN_ADVANCED);

    state.lbl_user = create_ctrl("STATIC", t("ftp.user"), 0, 256, 116, 120, 20, 0);
    state.user_edit = create_ctrl("EDIT", "", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 256, 138, 230, 24, ID_EDIT_USER);

    state.lbl_pass = create_ctrl("STATIC", t("ftp.password"), 0, 496, 116, 120, 20, 0);
    state.pass_edit = create_ctrl("EDIT", "", WS_BORDER.0 | WS_TABSTOP.0 | (ES_PASSWORD as u32) | (ES_AUTOHSCROLL as u32), 496, 138, 228, 24, ID_EDIT_PASS);
    state.btn_pass_eye = create_ctrl("BUTTON", "👁", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 728, 138, 28, 24, ID_BTN_PASS_EYE);

    state.lbl_path = create_ctrl("STATIC", t("ftp.remote_path"), 0, 256, 168, 250, 20, 0);
    state.path_edit = create_ctrl("EDIT", "/", WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32, 256, 190, 500, 24, ID_EDIT_PATH);

    // Fluent owner-drawn dark checkboxes + clickable static labels
    state.passive_chk = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 256, 224, 18, 18, ID_CHK_PASSIVE);
    state.lbl_passive = create_ctrl("STATIC", t("ftp.passive"), SS_NOTIFY, 278, 223, 130, 18, ID_LBL_PASSIVE);

    state.untrusted_ssl_chk = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 416, 224, 18, 18, ID_CHK_UNTRUSTED_SSL);
    state.lbl_untrusted = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.chk.untrusted"), SS_NOTIFY, 438, 223, 210, 18, ID_LBL_UNTRUSTED);

    state.anonymous_chk = create_ctrl("BUTTON", "", WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 256, 250, 18, 18, ID_CHK_ANONYMOUS);
    state.lbl_anonymous = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.chk.anonymous"), SS_NOTIFY, 278, 249, 200, 18, ID_LBL_ANONYMOUS);

    // MSAA names for the form: owner-drawn combos/lists have no adjacent-label inference, so the
    // explicit accessible names below are what Narrator/Inspect announce (t15).
    {
        use crate::ui::accessibility::label_control;
        label_control(state.site_list, t("ftp.saved_sites"), "");
        label_control(state.name_edit, t("ftp.site_name"), "");
        label_control(state.protocol_combo, t("ftp.label.protocol"), "");
        label_control(state.host_edit, t("ftp.host"), "");
        label_control(state.port_edit, t("ftp.port"), "");
        label_control(state.user_edit, t("ftp.user"), "");
        label_control(state.pass_edit, t("ftp.password"), "");
        label_control(state.btn_pass_eye, t("ftp.password"), "");
        label_control(state.path_edit, t("ftp.remote_path"), "");
        label_control(state.passive_chk, t("ftp.passive"), "");
        label_control(state.untrusted_ssl_chk, crate::ui::i18n::tf("ftp.chk.untrusted"), "");
        label_control(state.anonymous_chk, crate::ui::i18n::tf("ftp.chk.anonymous"), "");
        label_control(state.status_label, t("ftp.title"), "");
    }

    // Buttons
    state.btn_save = create_ctrl("BUTTON", t("ftp.btn.save"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 256, 466, 96, 32, ID_BTN_SAVE);
    state.btn_connect = create_ctrl("BUTTON", t("ftp.btn.test"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 360, 466, 136, 32, ID_BTN_CONNECT);
    state.btn_mount = create_ctrl("BUTTON", t("ftp.btn.mount"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 504, 466, 160, 32, ID_BTN_MOUNT);

    // Bottom Status & Close
    state.status_label = create_ctrl("STATIC", "", 0, 16, 514, 620, 30, 0);
    state.btn_close = create_ctrl("BUTTON", t("ftp.btn.close"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), 646, 510, 110, 32, ID_BTN_CLOSE);

    let mut client = RECT::default();
    if GetClientRect(state.hwnd, &mut client).is_ok() {
        layout_ftp_controls(state, client.right - client.left, client.bottom - client.top);
    }

    refresh_site_list(state);
}

unsafe fn layout_ftp_controls(state: &FtpDialogState, client_w: i32, client_h: i32) {
    let dpi = state.dpi.max(96) as i32;
    let px = |dip: i32| -> i32 { (dip * dpi) / 96 };
    let dip_w = ((client_w * 96) / dpi).max(740);
    let dip_h = ((client_h * 96) / dpi).max(380);

    let mv = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
        if !hwnd.is_invalid() {
            let _ = MoveWindow(hwnd, px(x), px(y), px(w.max(10)), px(h.max(10)), true);
        }
    };

    let btn_y = dip_h - 86;
    let status_y = dip_h - 42;
    let left_w = 220;
    let right_x = 252;
    let right_w = (dip_w - right_x - 16).max(460);

    // Left column
    mv(state.lbl_saved_sites, 16, 12, left_w, 20);
    mv(state.site_list, 16, 36, left_w, (btn_y - 46).max(160));
    mv(state.btn_new, 16, btn_y, 105, 32);
    mv(state.btn_delete, 130, btn_y, 106, 32);

    // Row 1: Site name + Protocol
    let proto_w = 260;
    let name_w = (right_w - proto_w - 12).max(160);
    let proto_x = right_x + name_w + 12;
    mv(state.lbl_site_name, right_x, 12, name_w, 20);
    mv(state.name_edit, right_x, 34, name_w, 24);
    mv(state.lbl_protocol, proto_x, 12, proto_w, 20);
    mv(state.protocol_combo, proto_x, 34, proto_w, 200);

    // Row 2: Host + Port + Advanced button
    let adv_w = 116;
    let port_w = 75;
    let host_w = (right_w - port_w - adv_w - 20).max(180);
    let port_x = right_x + host_w + 10;
    let adv_x = port_x + port_w + 10;
    mv(state.lbl_host, right_x, 64, host_w, 20);
    mv(state.host_edit, right_x, 86, host_w, 24);
    mv(state.lbl_port, port_x, 64, port_w, 20);
    mv(state.port_edit, port_x, 86, port_w, 24);
    mv(state.btn_advanced, adv_x, 85, adv_w, 26);

    // Row 3: User + Password + Eye toggle
    let user_w = (right_w - 12) / 2;
    let pass_x = right_x + user_w + 12;
    let eye_w = 28;
    let pass_w = (right_w - user_w - 12 - eye_w - 4).max(80);
    mv(state.lbl_user, right_x, 116, user_w, 20);
    mv(state.user_edit, right_x, 138, user_w, 24);
    mv(state.lbl_pass, pass_x, 116, pass_w + eye_w + 4, 20);
    mv(state.pass_edit, pass_x, 138, pass_w, 24);
    mv(state.btn_pass_eye, pass_x + pass_w + 4, 138, eye_w, 24);

    // Row 4: Remote path
    mv(state.lbl_path, right_x, 168, right_w, 20);
    mv(state.path_edit, right_x, 190, right_w, 24);

    // Row 5: Protocol-relevant checkboxes
    mv(state.passive_chk, right_x, 224, 18, 18);
    mv(state.lbl_passive, right_x + 22, 223, 130, 18);
    mv(state.untrusted_ssl_chk, right_x + 160, 224, 18, 18);
    mv(state.lbl_untrusted, right_x + 182, 223, 210, 18);
    mv(state.anonymous_chk, right_x, 250, 18, 18);
    mv(state.lbl_anonymous, right_x + 22, 249, 200, 18);

    // Action buttons row
    let gap = 8;
    let save_w = 100;
    let conn_w = 136;
    let mount_w = (right_w - save_w - conn_w - gap * 2).max(140);
    let conn_x = right_x + save_w + gap;
    let mount_x = conn_x + conn_w + gap;
    mv(state.btn_save, right_x, btn_y, save_w, 32);
    mv(state.btn_connect, conn_x, btn_y, conn_w, 32);
    mv(state.btn_mount, mount_x, btn_y, mount_w, 32);

    // Bottom status + close
    mv(state.status_label, 16, status_y + 4, dip_w - 148, 28);
    mv(state.btn_close, dip_w - 126, status_y, 110, 32);

    let _ = InvalidateRect(state.hwnd, None, false);
}



/// Enables/disables one connection control.
fn set_control_enabled(control: HWND, enabled: bool) {
    if !control.is_invalid() {
        // SAFETY: the control belongs to the dialog and lives for the whole dialog lifetime.
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(control, enabled);
        }
    }
}

/// Default port for a site-manager protocol.
fn default_port_for(proto: &str) -> u16 {
    crate::ui::remote_protocol_ui::default_port_for(proto)
}

fn set_control_visible(control: HWND, visible: bool) {
    if !control.is_invalid() {
        unsafe {
            let _ = ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// Shows/hides and enables/disables protocol-specific form fields dynamically.
fn apply_protocol_field_state(state: &FtpDialogState, proto: &str) {
    let nfs = proto == "nfs";
    let vis = crate::ui::remote_protocol_ui::ProtocolFieldVisibility::for_protocol(proto);
    let user_like = vis.show_credentials;
    let ftp_like = vis.show_passive;
    let tls_like = vis.show_untrusted_cert;
    for control in [
        state.user_edit,
        state.lbl_user,
        state.pass_edit,
        state.lbl_pass,
        state.btn_pass_eye,
    ] {
        set_control_enabled(control, user_like);
        set_control_visible(control, user_like);
    }
    for control in [
        state.passive_chk,
        state.lbl_passive,
        state.anonymous_chk,
        state.lbl_anonymous,
    ] {
        set_control_enabled(control, ftp_like);
        set_control_visible(control, ftp_like);
    }
    for control in [state.untrusted_ssl_chk, state.lbl_untrusted] {
        set_control_enabled(control, tls_like);
        set_control_visible(control, tls_like);
    }
    // The Advanced dialog covers FTP/TLS/timeout/charset options; NFSv3 has none of them.
    set_control_enabled(state.btn_advanced, !nfs);
    set_control_visible(state.btn_advanced, !nfs);

    let path_label = if nfs {
        t("ftp.nfs.export_path")
    } else {
        t("ftp.remote_path")
    };
    // SAFETY: both controls are live children of the dialog.
    unsafe {
        set_text(state.lbl_path, path_label);
    }
    crate::ui::accessibility::label_control(state.path_edit, path_label, "");
}

/// Connect options for the site currently being composed in the dialog.
///
/// The Advanced dialog writes into `draft_site`, so a not-yet-saved site still connects with the
/// timeout / keepalive / TLS range / charset / buffer size the user chose.
fn ftp_options(
    state: &FtpDialogState,
    passive: bool,
    accept_untrusted: bool,
) -> crate::core::remote::FtpConnectOptions {
    let mut options = state.draft_site.to_connect_options();
    options.passive = passive;
    options.accept_untrusted_certs = accept_untrusted;
    options.sanitized()
}

unsafe fn build_current_ftp_url(state: &FtpDialogState, _as_dest: bool) -> Result<String, String> {
    let proto_idx = SendMessageW(state.protocol_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
    let proto = match proto_idx {
        1 => "ftps_explicit",
        2 => "ftps_implicit",
        3 => "sftp",
        4 => "webdav",
        5 => "webdavs",
        6 => "nfs",
        _ => "ftp",
    };
    // SFTP/WebDAV are Pro features. The site fields stay editable and a site can be saved by any
    // user; the Pro check applies here because this URL is what a transfer will use.
    if (proto == "sftp" || proto == "webdav" || proto == "webdavs")
        && !crate::platform::license::is_pro_active()
    {
        return Err(t("ftp.status.pro_required").to_string());
    }

    let host = get_text(state.host_edit).trim().to_string();
    if host.is_empty() {
        return Err("Host cannot be empty.".to_string());
    }
    let default_port = default_port_for(proto);
    let port = get_text(state.port_edit).trim().parse::<u16>().unwrap_or(default_port);
    let user = get_text(state.user_edit).trim().to_string();
    let pass = get_text(state.pass_edit);
    let base_path = get_text(state.path_edit).trim().to_string();
    let use_ssl = matches!(proto, "ftps_explicit" | "ftps_implicit" | "webdavs");

    let scheme = match proto {
        "ftps_explicit" | "ftps_implicit" => "ftps",
        "sftp" => "sftp",
        "webdav" => "webdav",
        "webdavs" => "webdavs",
        "nfs" => "nfs",
        _ => "ftp",
    };

    let enc = crate::core::remote::percent_encode_userinfo;
    // Passwords never go into the URL (it is shown in the main UI); they are kept in a
    // session-only cache and resolved by RemoteEndpoint::parse at transfer time.
    if proto != "nfs" && !user.is_empty() && !pass.is_empty() {
        crate::core::remote::remember_session_password(&host, port, &user, &pass);
    }
    let auth = if proto == "nfs" || user.is_empty() {
        String::new()
    } else {
        format!("{}@", enc(&user))
    };

    // WebDAV ports default to 80/443, SFTP to 22 and NFSv3 to 2049; a non-default port is emitted.
    let port_part = match proto {
        "webdav" => if port == 80 { String::new() } else { format!(":{}", port) },
        "webdavs" => if port == 443 { String::new() } else { format!(":{}", port) },
        "nfs" => if port == default_port { String::new() } else { format!(":{}", port) },
        "sftp" => if port == 22 { String::new() } else { format!(":{}", port) },
        _ => {
            if (use_ssl && port == 990) || (!use_ssl && port == 21) {
                String::new()
            } else {
                format!(":{}", port)
            }
        }
    };

    let mut final_path = if base_path.is_empty() { "/".to_string() } else { base_path };
    if !final_path.starts_with('/') {
        final_path = format!("/{}", final_path);
    }
    if !final_path.ends_with('/') {
        final_path.push('/');
    }

    Ok(format!("{}://{}{}{}{}", scheme, auth, host, port_part, final_path))
}

unsafe fn refresh_site_list(state: &mut FtpDialogState) {
    let _ = SendMessageW(state.site_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    for site in &state.sites {
        let display = format!("{} ({}:{})", site.name, site.host, site.port);
        let wide = to_wide(&display);
        let _ = SendMessageW(state.site_list, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
    }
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

unsafe fn set_port_auto(state: &mut FtpDialogState, port: &str) {
    state.suppress_port_track = true;
    set_text(state.port_edit, port);
    state.suppress_port_track = false;
}

unsafe fn draw_fluent_checkbox(hdc: HDC, rect: &RECT, checked: bool, is_dark: bool) {
    crate::ui::dark_controls::draw_fluent_checkbox(hdc, rect, checked, true, is_dark);
}

unsafe fn handle_ftp_dlg_msg(
    state_ptr: *mut FtpDialogState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_GETMINMAXINFO => {
            let dpi = if !state_ptr.is_null() { (*state_ptr).dpi.max(96) } else { 96 };
            let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
            let mut min_rect = RECT {
                left: 0,
                top: 0,
                right: px(760),
                bottom: px(380),
            };
            let style = WS_POPUP
                | WS_CAPTION
                | WS_SYSMENU
                | WS_THICKFRAME
                | WS_MINIMIZEBOX
                | WS_MAXIMIZEBOX;
            let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
            let _ = AdjustWindowRectEx(&mut min_rect, style, false, ex_style);
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = min_rect.right - min_rect.left;
            mmi.ptMinTrackSize.y = min_rect.bottom - min_rect.top;
            LRESULT(0)
        }
        WM_SIZE => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let client_w = (lparam.0 & 0xFFFF) as i16 as i32;
                let client_h = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if client_w > 0 && client_h > 0 {
                    layout_ftp_controls(state, client_w, client_h);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                windows::Win32::Graphics::Gdi::FillRect(
                    HDC(wparam.0 as *mut core::ffi::c_void),
                    &client,
                    state.canvas_brush,
                );
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        crate::ui::dark_controls::WM_MEASURE_ITEM => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let measure = &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                if measure.CtlType.0 == crate::ui::dark_controls::ODT_COMBOBOX_TYPE {
                    let state = &*state_ptr;
                    measure.itemHeight = ((22 * state.dpi as i32) / 96) as u32;
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                let combo_colors = crate::ui::dark_controls::DarkControlColors {
                    sunken_brush: state.sunken_brush,
                    selection_brush: state.accent_brush,
                    text: state.text_primary,
                    text_disabled: state.text_primary,
                    selection_text: to_color_ref(if state.is_dark {
                        theme::dark::K_TEXT_ON_ACCENT
                    } else {
                        theme::K_TEXT_ON_ACCENT
                    }),
                };
                if crate::ui::dark_controls::draw_combo_item(dis, &combo_colors, state.font) {
                    return LRESULT(1);
                }
                match dis.CtlID as i32 {
                    ID_CHK_PASSIVE => {
                        draw_fluent_checkbox(dis.hDC, &dis.rcItem, state.passive_checked, state.is_dark);
                        return LRESULT(1);
                    }
                    ID_CHK_UNTRUSTED_SSL => {
                        draw_fluent_checkbox(dis.hDC, &dis.rcItem, state.untrusted_checked, state.is_dark);
                        return LRESULT(1);
                    }
                    ID_CHK_ANONYMOUS => {
                        draw_fluent_checkbox(dis.hDC, &dis.rcItem, state.anonymous_checked, state.is_dark);
                        return LRESULT(1);
                    }
                    _ => {}
                }
                let (txt, accent) = match dis.CtlID as i32 {
                    ID_BTN_NEW => (t("ftp.btn.new"), false),
                    ID_BTN_DELETE => (t("ftp.btn.delete"), false),
                    ID_BTN_SAVE => (t("ftp.btn.save"), false),
                    ID_BTN_PASS_EYE => (if state.show_password { "🔒" } else { "👁" }, false),
                    ID_BTN_CONNECT => (t("ftp.btn.test"), false),
                    ID_BTN_MOUNT => (t("ftp.btn.mount"), true),
                    ID_BTN_ADVANCED => (crate::ui::i18n::tf("ftp.btn.advanced"), false),
                    ID_BTN_CLOSE => (t("ftp.btn.close"), false),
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
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                let child = HWND(lparam.0 as *mut core::ffi::c_void);
                SetBkMode(dc, TRANSPARENT);
                SetBkColor(dc, state.canvas_color);
                if child == state.status_label {
                    SetTextColor(dc, state.accent_color);
                } else {
                    SetTextColor(dc, state.text_primary);
                }
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetBkColor(dc, state.sunken_color);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.sunken_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            let _ = hwnd;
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
            let _ = hwnd;
            if state_ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let state = &mut *state_ptr;
            let id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;

fn protocol_to_idx(proto: &str) -> usize {
    crate::ui::remote_protocol_ui::protocol_to_index(proto).min(6)
}

fn idx_to_protocol(idx: usize) -> &'static str {
    crate::ui::remote_protocol_ui::index_to_protocol(idx.min(6))
}

            match id {
                ID_EDIT_PORT if notify == EN_CHANGE as u16 => {
                    if !state.suppress_port_track {
                        state.port_manually_edited = true;
                    }
                }
                ID_COMBO_PROTOCOL if notify == CBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.protocol_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    let proto = idx_to_protocol(sel);
                    let cur_port = get_text(state.port_edit).trim().to_string();
                    let is_default_or_empty = cur_port.is_empty()
                        || matches!(cur_port.as_str(), "21" | "990" | "22" | "80" | "443" | "2049");
                    if !state.port_manually_edited || is_default_or_empty {
                        set_port_auto(state, &default_port_for(proto).to_string());
                        state.port_manually_edited = false;
                    }
                    match sel {
                        3 => {
                            set_text(
                                state.status_label,
                                if crate::platform::license::is_pro_active() {
                                    t("ftp.status.sftp_ready")
                                } else {
                                    t("ftp.status.sftp_pro")
                                },
                            );
                        }
                        4 | 5 => {
                            if !crate::platform::license::is_pro_active() {
                                set_text(state.status_label, t("ftp.status.pro_required"));
                            }
                        }
                        6 => {
                            set_text(state.status_label, t("ftp.status.nfs_ready"));
                        }
                        _ => {}
                    }
                    apply_protocol_field_state(state, proto);
                }
                ID_BTN_PASS_EYE => {
                    state.show_password = !state.show_password;
                    let ch = if state.show_password { 0 } else { 0x25CF };
                    SendMessageW(state.pass_edit, EM_SETPASSWORDCHAR_MSG, WPARAM(ch), LPARAM(0));
                    let _ = InvalidateRect(state.pass_edit, None, true);
                    let _ = InvalidateRect(state.btn_pass_eye, None, false);
                }
                ID_CHK_PASSIVE | ID_LBL_PASSIVE if notify == CLICKED_NOTIFICATION => {
                    state.passive_checked = !state.passive_checked;
                    let _ = InvalidateRect(state.passive_chk, None, false);
                }
                ID_CHK_UNTRUSTED_SSL | ID_LBL_UNTRUSTED if notify == CLICKED_NOTIFICATION => {
                    state.untrusted_checked = !state.untrusted_checked;
                    let _ = InvalidateRect(state.untrusted_ssl_chk, None, false);
                }
                ID_CHK_ANONYMOUS | ID_LBL_ANONYMOUS if notify == CLICKED_NOTIFICATION => {
                    state.anonymous_checked = !state.anonymous_checked;
                    let _ = InvalidateRect(state.anonymous_chk, None, false);
                    if state.anonymous_checked {
                        set_text(state.user_edit, "anonymous");
                        set_text(state.pass_edit, "guest@supercopy.org");
                        set_text(state.status_label, crate::ui::i18n::tf("ftp.status.anonymous_on"));
                    }
                }
                ID_SITE_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.site_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(site) = state.sites.get(sel).cloned() {
                        state.selected_site_idx = sel as i32;
                        state.draft_site = site.clone();
                        set_text(state.name_edit, &site.name);
                        let p_idx = protocol_to_idx(&site.protocol);
                        SendMessageW(state.protocol_combo, CB_SETCURSEL, WPARAM(p_idx), LPARAM(0));
                        set_text(state.host_edit, &site.host);
                        set_port_auto(state, &site.port.to_string());
                        state.port_manually_edited = false;
                        set_text(state.user_edit, &site.user);
                        let decrypted = decrypt_password(&site.encrypted_password).unwrap_or_default();
                        set_text(state.pass_edit, &decrypted);
                        set_text(state.path_edit, &site.remote_path);

                        state.passive_checked = site.passive;
                        state.untrusted_checked = site.accept_untrusted_certs;
                        state.anonymous_checked = site.user.eq_ignore_ascii_case("anonymous");
                        let _ = InvalidateRect(state.passive_chk, None, false);
                        let _ = InvalidateRect(state.untrusted_ssl_chk, None, false);
                        let _ = InvalidateRect(state.anonymous_chk, None, false);

                        set_text(state.status_label, site.name.trim());
                        apply_protocol_field_state(state, idx_to_protocol(p_idx));
                    }
                }
                ID_BTN_NEW => {
                    state.selected_site_idx = -1;
                    state.draft_site = FtpSite::default();
                    set_text(state.name_edit, "");
                    SendMessageW(state.protocol_combo, CB_SETCURSEL, WPARAM(0), LPARAM(0));
                    set_text(state.host_edit, "");
                    set_port_auto(state, "21");
                    state.port_manually_edited = false;
                    set_text(state.user_edit, "");
                    set_text(state.pass_edit, "");
                    set_text(state.path_edit, "/");
                    state.passive_checked = true;
                    state.untrusted_checked = false;
                    state.anonymous_checked = false;
                    let _ = InvalidateRect(state.passive_chk, None, false);
                    let _ = InvalidateRect(state.untrusted_ssl_chk, None, false);
                    let _ = InvalidateRect(state.anonymous_chk, None, false);
                    set_text(state.status_label, "");
                    apply_protocol_field_state(state, "ftp");
                    let _ = SetFocus(state.host_edit);
                }
                ID_BTN_ADVANCED => {
                    let mut current_site = if state.selected_site_idx >= 0 && (state.selected_site_idx as usize) < state.sites.len() {
                        state.sites[state.selected_site_idx as usize].clone()
                    } else if !state.draft_site.name.is_empty() || !state.draft_site.host.is_empty() {
                        state.draft_site.clone()
                    } else {
                        FtpSite::default()
                    };
                    current_site.name = get_text(state.name_edit).trim().to_string();
                    let proto_idx = SendMessageW(state.protocol_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    let proto = idx_to_protocol(proto_idx);
                    current_site.protocol = proto.to_string();
                    current_site.host = get_text(state.host_edit).trim().to_string();
                    current_site.port = get_text(state.port_edit).trim().parse::<u16>()
                        .unwrap_or(default_port_for(proto));
                    current_site.user = get_text(state.user_edit).trim().to_string();
                    current_site.remote_path = get_text(state.path_edit).trim().to_string();
                    current_site.passive = state.passive_checked;
                    current_site.use_ssl = matches!(proto, "ftps_explicit" | "ftps_implicit" | "webdavs");
                    current_site.accept_untrusted_certs = state.untrusted_checked;

                    if crate::ui::ftp_advanced_dialog::show_ftp_advanced_dialog(hwnd, &mut current_site, state.is_dark, state.dpi) {
                        state.passive_checked = current_site.passive;
                        state.untrusted_checked = current_site.accept_untrusted_certs;
                        let _ = InvalidateRect(state.passive_chk, None, false);
                        let _ = InvalidateRect(state.untrusted_ssl_chk, None, false);

                        // Keep the advanced fields as the pending draft so "Save site" persists them
                        // even when the site has not been created yet.
                        state.draft_site = current_site.clone();

                        if state.selected_site_idx >= 0 && (state.selected_site_idx as usize) < state.sites.len() {
                            state.sites[state.selected_site_idx as usize] = current_site;
                            let save_note = match save_sites(&state.sites) {
                                Ok(()) => crate::ui::i18n::tf("ftp.status.adv_saved").to_string(),
                                Err(e) => crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("ftp.status.adv_save_err"),
                                    &[&e],
                                ),
                            };
                            refresh_site_list(state);
                            set_text(state.status_label, &save_note);
                        } else {
                            set_text(state.status_label, crate::ui::i18n::tf("ftp.status.adv_applied"));
                        }
                    }
                }
                ID_BTN_SAVE => {
                    let name = get_text(state.name_edit).trim().to_string();
                    let proto_idx = SendMessageW(state.protocol_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    let protocol = idx_to_protocol(proto_idx).to_string();
                    let proto = protocol.as_str();
                    let host = get_text(state.host_edit).trim().to_string();
                    let mut port = get_text(state.port_edit).trim().parse::<u16>().unwrap_or(default_port_for(proto));
                    if (proto == "ftp" || proto == "ftps_explicit") && port == 22 {
                        port = 21;
                        set_port_auto(state, "21");
                        set_text(state.status_label, crate::ui::i18n::tf("ftp.status.port22_ftp"));
                    } else if proto == "ftps_implicit" && port == 22 {
                        port = 990;
                        set_port_auto(state, "990");
                        set_text(state.status_label, crate::ui::i18n::tf("ftp.status.port22_ftps"));
                    }
                    let user = get_text(state.user_edit).trim().to_string();
                    let pass = get_text(state.pass_edit);
                    let remote_path = get_text(state.path_edit).trim().to_string();
                    let passive = state.passive_checked;
                    let use_ssl = matches!(proto, "ftps_explicit" | "ftps_implicit" | "webdavs");
                    let accept_untrusted = state.untrusted_checked;

                    if name.is_empty() || host.is_empty() {
                        set_text(state.status_label, t("site.err.required_fields"));
                        return LRESULT(0);
                    }

                    let enc_pass = match encrypt_password(&pass) {
                        Ok(p) => p,
                        Err(e) => {
                            set_text(
                                state.status_label,
                                &crate::ui::i18n::fill_template(t("site.err.encrypt_failed"), &[&e]),
                            );
                            return LRESULT(0);
                        }
                    };
                    let mut new_site = if state.selected_site_idx >= 0 && (state.selected_site_idx as usize) < state.sites.len() {
                        state.sites[state.selected_site_idx as usize].clone()
                    } else if !state.draft_site.name.is_empty() || !state.draft_site.host.is_empty() {
                        // Preserve the advanced settings applied from the Advanced dialog.
                        state.draft_site.clone()
                    } else {
                        FtpSite::default()
                    };
                    new_site.name = name.clone();
                    new_site.protocol = protocol;
                    new_site.host = host;
                    new_site.port = port;
                    new_site.user = user;
                    new_site.encrypted_password = enc_pass;
                    new_site.remote_path = remote_path;
                    new_site.passive = passive;
                    new_site.use_ssl = use_ssl;
                    new_site.accept_untrusted_certs = accept_untrusted;

                    state.draft_site = new_site.clone();
                    if let Some(pos) = state.sites.iter().position(|s| s.name == name) {
                        state.sites[pos] = new_site;
                        state.selected_site_idx = pos as i32;
                    } else {
                        state.sites.push(new_site);
                        state.selected_site_idx = (state.sites.len() - 1) as i32;
                    }

                    let status = match save_sites(&state.sites) {
                        Ok(()) => format!("Site '{}' saved successfully (DPAPI encrypted).", name),
                        Err(e) => format!("Error: could not save site '{}': {}", name, e),
                    };
                    refresh_site_list(state);
                    set_text(state.status_label, &status);
                }
                ID_BTN_DELETE => {
                    let sel = SendMessageW(state.site_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if sel < state.sites.len() {
                        let removed = state.sites.remove(sel);
                        let _ = save_sites(&state.sites);
                        refresh_site_list(state);
                        set_text(
                            state.status_label,
                            &crate::ui::i18n::fill_template(t("site.status.deleted"), &[&removed.name]),
                        );
                    }
                }
                ID_BTN_CONNECT => {
                    let proto_idx = SendMessageW(state.protocol_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    let proto = idx_to_protocol(proto_idx);
                    if (proto == "sftp" || proto == "webdav" || proto == "webdavs") && !crate::platform::license::is_pro_active() {
                        set_text(state.status_label, t("ftp.status.pro_required"));
                        return LRESULT(0);
                    }

                    let host = get_text(state.host_edit).trim().to_string();
                    let mut port = get_text(state.port_edit).trim().parse::<u16>().unwrap_or(default_port_for(proto));
                    if (proto == "ftp" || proto == "ftps_explicit") && port == 22 {
                        port = 21;
                        set_port_auto(state, "21");
                    } else if proto == "ftps_implicit" && port == 22 {
                        port = 990;
                        set_port_auto(state, "990");
                    }
                    let user = get_text(state.user_edit).trim().to_string();
                    let pass = get_text(state.pass_edit);
                    let path = get_text(state.path_edit).trim().to_string();
                    let passive = state.passive_checked;
                    let use_ssl = matches!(proto, "ftps_explicit" | "ftps_implicit" | "webdavs");
                    let accept_untrusted = state.untrusted_checked;

                    if host.is_empty() {
                        set_text(state.status_label, crate::ui::i18n::tf("ftp.status.host_required"));
                        return LRESULT(0);
                    }

                    let port_s = port.to_string();
                    set_text(
                        state.status_label,
                        &crate::ui::i18n::fill_template(
                            crate::ui::i18n::tf("ftp.status.testing"),
                            &[&host, &port_s, proto],
                        ),
                    );
                    let t0 = std::time::Instant::now();

                    if proto == "sftp" {
                        if user.is_empty() {
                            set_text(state.status_label, crate::ui::i18n::tf("ftp.status.sftp_user_req"));
                            return LRESULT(0);
                        }
                        let password = if pass.is_empty() { None } else { Some(pass.as_str()) };
                        let ssh_options = crate::core::remote::ssh::sftp::sftp_options_from(
                            &ftp_options(state, passive, accept_untrusted),
                            Some(Box::new(crate::ui::host_key::InlineHostKeyPrompter::new(hwnd))),
                        );
                        let res = crate::core::remote::SftpClient::new()
                            .and_then(|client| {
                                client.connect_with_options(&host, port, &user, password, ssh_options)
                            })
                            .map(|mut session| {
                                session.disconnect("test complete");
                            });
                        match res {
                            Ok(()) => {
                                let ms = t0.elapsed().as_millis().to_string();
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_ok"),
                                        &[&ms, "SSH/SFTP"],
                                    ),
                                );
                            }
                            Err(e) => {
                                let masked = crate::core::remote::mask_url_password(&e);
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_fail"),
                                        &["SFTP", &masked],
                                    ),
                                );
                                crate::platform::console::log_event("UI-SFTP", &format!("SFTP {}:{} failed:\n{}", host, port, masked));
                            }
                        }
                        return LRESULT(0);
                    }

                    if proto == "nfs" {
                        let search_path = if path.is_empty() {
                            "/".to_string()
                        } else if path.starts_with('/') {
                            path.clone()
                        } else {
                            format!("/{}", path)
                        };
                        let url = format!("nfs://{}{}{}", host, if port == 2049 { String::new() } else { format!(":{}", port) }, search_path);
                        let res = match crate::core::remote::RemoteEndpoint::parse(&url) {
                            crate::core::remote::RemoteEndpoint::Nfs3 {
                                host, port, mount_port, export, uid, gid, ..
                            } => crate::core::remote::NfsClient::new().and_then(|client| {
                                client.connect(&host, port, mount_port, &export, uid, gid)
                            }).map(|mut session| {
                                session.disconnect("test complete");
                            }),
                            _ => Err(format!("NFS URL could not be parsed: {}", url)),
                        };
                        match res {
                            Ok(()) => {
                                let ms = t0.elapsed().as_millis().to_string();
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_ok"),
                                        &[&ms, "NFSv3"],
                                    ),
                                );
                            }
                            Err(e) => {
                                let masked = crate::core::remote::mask_url_password(&e);
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_fail"),
                                        &["NFS", &masked],
                                    ),
                                );
                                crate::platform::console::log_event("UI-NFS", &format!("NFS {}:{} failed:\n{}", host, port, masked));
                            }
                        }
                        return LRESULT(0);
                    }

                    if proto == "webdav" || proto == "webdavs" {
                        let u_opt = if user.is_empty() { None } else { Some(user.as_str()) };
                        let p_opt = if pass.is_empty() { None } else { Some(pass.as_str()) };
                        let res = crate::core::remote::webdav::WebDavSession::connect(
                            &host, port, use_ssl, u_opt, p_opt, accept_untrusted, "/", 60,
                        )
                        .and_then(|session| session.probe());
                        match res {
                            Ok(()) => {
                                let ms = t0.elapsed().as_millis().to_string();
                                let tls_tag = if use_ssl { "WebDAVS" } else { "WebDAV" };
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_ok"),
                                        &[&ms, tls_tag],
                                    ),
                                );
                            }
                            Err(e) => {
                                let masked = crate::core::remote::mask_url_password(&e);
                                set_text(
                                    state.status_label,
                                    &crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("ftp.status.conn_fail"),
                                        &["WebDAV", &masked],
                                    ),
                                );
                                crate::platform::console::log_event("UI-WEBDAV", &format!("WebDAV {}:{} failed:\n{}", host, port, masked));
                            }
                        }
                        return LRESULT(0);
                    }

                    let client = match FtpClient::new() {
                        Ok(c) => c,
                        Err(e) => {
                            set_text(
                                state.status_label,
                                &crate::ui::i18n::fill_template(t("site.err.wininet"), &[&e]),
                            );
                            return LRESULT(0);
                        }
                    };
                    let u_opt = if user.is_empty() { None } else { Some(user.as_str()) };
                    let p_opt = if pass.is_empty() { None } else { Some(pass.as_str()) };
                    match client.connect_with_options(&host, port, u_opt, p_opt, use_ssl, ftp_options(state, passive, accept_untrusted)) {
                        Ok(_session) => {
                            let ms = t0.elapsed().as_millis().to_string();
                            let tls_tag = if use_ssl { "FTPS" } else { "FTP" };
                            set_text(
                                state.status_label,
                                &crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("ftp.status.conn_ok"),
                                    &[&ms, tls_tag],
                                ),
                            );
                        }
                        Err(e) => {
                            let first_line = e.lines().next().unwrap_or(&e).to_string();
                            set_text(
                                state.status_label,
                                &crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("ftp.status.conn_fail_generic"),
                                    &[&first_line],
                                ),
                            );
                            crate::platform::console::log_event("UI-FTP", &format!("FTP {}:{} failed:\n{}", host, port, e));
                        }
                    };
                }
                ID_BTN_MOUNT => {
                    let as_dest = state.default_as_dest;
                    match build_current_ftp_url(state, as_dest) {
                        Ok(url) => {
                            state.chosen_as_dest = as_dest;
                            state.selected_url = Some(url);
                            let _ = DestroyWindow(hwnd);
                        }
                        Err(err) => {
                            set_text(state.status_label, &err);
                        }
                    }
                }
                ID_BTN_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let _ = DeleteObject(HGDIOBJ(state.canvas_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.surface_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.sunken_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.accent_brush.0));
                let _ = DeleteObject(HGDIOBJ(state.font.0));
                let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
