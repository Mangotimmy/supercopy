//! Native Win32 Fluent Dark WinSCP-style Advanced Site Settings Dialog.
//!
//! Provides granular connection, TLS/SSL, environment, and transfer settings
//! with Fluent dark checkboxes, owner-drawn category pills, and protocol-aware
//! visibility (e.g. hiding SSH host-key verification outside SFTP).

#![allow(non_snake_case, dead_code)]

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetStockObject, RoundRect,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, NULL_PEN, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowTextLengthW,
    GetWindowTextW, SendMessageW, ShowWindow, BS_OWNERDRAW, CBS_DROPDOWNLIST, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, ES_AUTOHSCROLL, ES_NUMBER, LBN_SELCHANGE, LBS_NOTIFY,
    LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_GETCURSEL, LB_SETCURSEL, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_GETOBJECT,
    WM_NCDESTROY, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const SS_NOTIFY: u32 = 0x0100;
const LBS_HASSTRINGS_FLAG: u32 = 0x0040;
const ODT_LISTBOX_TYPE: u32 = 2;
/// `STN_CLICKED` / `BN_CLICKED`.
const CLICKED_NOTIFICATION: u16 = 0;

use crate::core::path_utils::to_wide;
use crate::core::remote::credentials::FtpSite;
use crate::ui::dark_controls;
use crate::ui::i18n::t;
use crate::ui::theme::{self, draw_fluent_button, ColorToken};

const ID_CATEGORY_LIST: i32 = 3001;
const ID_BTN_OK: i32 = 3002;
const ID_BTN_CANCEL: i32 = 3003;

// Category 0: Connection
const ID_EDIT_TIMEOUT: i32 = 3103;
const ID_CHK_KEEPALIVE: i32 = 3104;
const ID_LBL_KEEPALIVE: i32 = 3105;
const ID_EDIT_KEEPALIVE: i32 = 3106;
const ID_COMBO_IP_VER: i32 = 3107;
const ID_COMBO_HOST_KEY: i32 = 3108;
const ID_CHK_USER_KNOWN_HOSTS: i32 = 3109;
const ID_LBL_HOST_KEY: i32 = 3110;
const ID_LBL_USER_KNOWN_HOSTS: i32 = 3111;

// Category 1: TLS/SSL
const ID_COMBO_MIN_TLS: i32 = 3201;
const ID_COMBO_MAX_TLS: i32 = 3202;
const ID_CHK_REUSE_SESSION: i32 = 3203;
const ID_LBL_REUSE_SESSION: i32 = 3204;
const ID_CHK_UNTRUSTED: i32 = 3205;
const ID_LBL_UNTRUSTED: i32 = 3206;

// Category 2: Environment
const ID_COMBO_CHARSET: i32 = 3301;
const ID_CHK_CACHE_DIR: i32 = 3302;
const ID_LBL_CACHE_DIR: i32 = 3303;

// Category 3: Transfer
const ID_COMBO_XFER_MODE: i32 = 3401;
const ID_COMBO_BUFFER_SIZE: i32 = 3402;

const CATEGORY_LABEL_KEYS: [&str; 4] = [
    "ftp.adv.cat.connection",
    "ftp.adv.cat.tls",
    "ftp.adv.cat.charset",
    "ftp.adv.cat.transfer",
];

struct FtpAdvState {
    site: FtpSite,
    saved: bool,
    is_dark: bool,
    dpi: u32,
    hwnd: HWND,

    // Left category list
    category_list: HWND,

    // Controls grouped by page (for show/hide switching)
    page_0_controls: Vec<HWND>,
    ssh_host_key_controls: Vec<HWND>,
    page_1_controls: Vec<HWND>,
    page_2_controls: Vec<HWND>,
    page_3_controls: Vec<HWND>,

    // Specific input handles & checkbox states
    edit_timeout: HWND,
    chk_keepalive: HWND,
    keepalive_checked: bool,
    edit_keepalive: HWND,
    combo_ip_ver: HWND,
    combo_host_key: HWND,
    chk_user_known_hosts: HWND,
    user_known_hosts_checked: bool,

    combo_min_tls: HWND,
    combo_max_tls: HWND,
    chk_reuse_session: HWND,
    reuse_session_checked: bool,
    chk_untrusted: HWND,
    untrusted_checked: bool,

    combo_charset: HWND,
    chk_cache_dir: HWND,
    cache_dir_checked: bool,

    combo_xfer_mode: HWND,
    combo_buffer_size: HWND,

    btn_ok: HWND,
    btn_cancel: HWND,

    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    sunken_brush: HBRUSH,
    accent_brush: HBRUSH,
    font: HFONT,
    bold_font: HFONT,
    canvas_color: COLORREF,
    sunken_color: COLORREF,
    text_primary: COLORREF,
    muted_color: COLORREF,
    selection_text: COLORREF,
}

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        ((color.rgb >> 16) & 0xFF)
            | (((color.rgb >> 8) & 0xFF) << 8)
            | ((color.rgb & 0xFF) << 16),
    )
}

fn create_font(dpi: u32, size_dip: i32, weight: i32) -> HFONT {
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

/// Displays the Advanced Site Settings dialog modally.
/// Updates `site` in-place and returns `true` if OK was clicked.
pub fn show_ftp_advanced_dialog(
    parent: HWND,
    site: &mut FtpSite,
    is_dark: bool,
    parent_dpi: u32,
) -> bool {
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
    let muted_color = to_color_ref(pal.colors[ColorToken::TextSecondary as usize]);
    let accent_color = to_color_ref(pal.colors[ColorToken::Accent as usize]);
    let selection_text = to_color_ref(pal.colors[ColorToken::TextOnAccent as usize]);

    let canvas_brush = unsafe { CreateSolidBrush(canvas_color) };
    let surface_brush = unsafe { CreateSolidBrush(surface_color) };
    let sunken_brush = unsafe { CreateSolidBrush(sunken_color) };
    let accent_brush = unsafe { CreateSolidBrush(accent_color) };

    let font = create_font(dpi, 13, FW_NORMAL.0 as i32);
    let bold_font = create_font(dpi, 13, FW_SEMIBOLD.0 as i32);

    let mut state = Box::new(FtpAdvState {
        site: site.clone(),
        saved: false,
        is_dark,
        dpi,
        hwnd: HWND::default(),
        category_list: HWND::default(),
        page_0_controls: Vec::new(),
        ssh_host_key_controls: Vec::new(),
        page_1_controls: Vec::new(),
        page_2_controls: Vec::new(),
        page_3_controls: Vec::new(),
        edit_timeout: HWND::default(),
        chk_keepalive: HWND::default(),
        keepalive_checked: site.keepalive_enabled,
        edit_keepalive: HWND::default(),
        combo_ip_ver: HWND::default(),
        combo_host_key: HWND::default(),
        chk_user_known_hosts: HWND::default(),
        user_known_hosts_checked: site.use_user_known_hosts,
        combo_min_tls: HWND::default(),
        combo_max_tls: HWND::default(),
        chk_reuse_session: HWND::default(),
        reuse_session_checked: site.reuse_tls_session,
        chk_untrusted: HWND::default(),
        untrusted_checked: site.accept_untrusted_certs,
        combo_charset: HWND::default(),
        chk_cache_dir: HWND::default(),
        cache_dir_checked: site.cache_directory,
        combo_xfer_mode: HWND::default(),
        combo_buffer_size: HWND::default(),
        btn_ok: HWND::default(),
        btn_cancel: HWND::default(),
        canvas_brush,
        surface_brush,
        sunken_brush,
        accent_brush,
        font,
        bold_font,
        canvas_color,
        sunken_color,
        text_primary,
        muted_color,
        selection_text,
    });

    let _backdrop = dark_controls::show_modal_backdrop(parent, is_dark);

    let state_ptr = &mut *state as *mut FtpAdvState;
    let trimmed_name = site.name.trim();
    let title_str = if trimmed_name.is_empty() || trimmed_name == "New Connection" {
        crate::ui::i18n::tf("ftp.adv.title").to_string()
    } else {
        crate::ui::i18n::fill_template(crate::ui::i18n::tf("ftp.adv.title_named"), &[trimmed_name])
    };

    crate::ui::fluent_dialog::run_fluent_modal(
        parent,
        &title_str,
        680,
        470,
        is_dark,
        dpi,
        |hwnd, _theme| unsafe {
            (*state_ptr).hwnd = hwnd;
            build_adv_controls(&mut *state_ptr);
        },
        |hwnd, msg, wparam, lparam, _theme| {
            if msg == WM_GETOBJECT {
                return None;
            }
            Some(unsafe { handle_ftp_adv_dlg_msg(state_ptr, hwnd, msg, wparam, lparam) })
        },
    );

    if state.saved {
        *site = state.site;
        true
    } else {
        false
    }
}

unsafe fn build_adv_controls(state: &mut FtpAdvState) {
    let hwnd = state.hwnd;
    let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
        .unwrap_or_default();
    let dpi = state.dpi;
    let px = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };

    let create_ctrl =
        |class: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| -> HWND {
            let w_cls = to_wide(class);
            let w_txt = to_wide(text);
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(w_cls.as_ptr()),
                PCWSTR::from_raw(w_txt.as_ptr()),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                px(x),
                px(y),
                px(w),
                px(h),
                Some(&hwnd),
                windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut _),
                instance,
                None,
            )
            .unwrap_or_default();

            if !ctrl.is_invalid() {
                SendMessageW(
                    ctrl,
                    windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                    WPARAM(state.font.0 as usize),
                    LPARAM(1),
                );
                if class.eq_ignore_ascii_case("COMBOBOX") {
                    dark_controls::disable_theming(ctrl);
                    dark_controls::set_combo_item_height(ctrl, px(22));
                    dark_controls::subclass_dark_combo(ctrl, state.is_dark);
                } else if class.eq_ignore_ascii_case("EDIT") {
                    dark_controls::set_window_theme(
                        ctrl,
                        if state.is_dark {
                            Some("DarkMode_Explorer")
                        } else {
                            None
                        },
                    );
                }
            }
            ctrl
        };

    // Left category list (Fluent left-accent owner-drawn pills, borderless)
    state.category_list = create_ctrl(
        "LISTBOX",
        "",
        WS_VSCROLL.0
            | WS_TABSTOP.0
            | (LBS_OWNERDRAWFIXED as u32)
            | LBS_HASSTRINGS_FLAG
            | (LBS_NOTIFY as u32),
        16,
        16,
        178,
        390,
        ID_CATEGORY_LIST,
    );
    dark_controls::disable_theming(state.category_list);

    for cat_key in &CATEGORY_LABEL_KEYS {
        let w = to_wide(crate::ui::i18n::tf(cat_key));
        SendMessageW(
            state.category_list,
            LB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    SendMessageW(state.category_list, LB_SETCURSEL, WPARAM(0), LPARAM(0));

    // Right Panel - Page 0: Connection
    let p0_x = 212;
    let p0_w = 440;
    let l1 = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.cat.connection"), 0, p0_x, 16, p0_w, 20, 0);
    SendMessageW(
        l1,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_0_controls.push(l1);

    let l_to = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.timeout_label"), 0, p0_x, 46, 260, 20, 0);
    state.edit_timeout = create_ctrl(
        "EDIT",
        &state.site.timeout_secs.to_string(),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32,
        p0_x + 270,
        44,
        80,
        24,
        ID_EDIT_TIMEOUT,
    );
    state.page_0_controls.push(l_to);
    state.page_0_controls.push(state.edit_timeout);

    let l2 = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.keepalive_section"), 0, p0_x, 86, p0_w, 20, 0);
    SendMessageW(
        l2,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_0_controls.push(l2);

    state.chk_keepalive = create_ctrl(
        "BUTTON",
        "",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        p0_x,
        114,
        18,
        18,
        ID_CHK_KEEPALIVE,
    );
    let l_ka = create_ctrl(
        "STATIC",
        crate::ui::i18n::tf("ftp.adv.keepalive_chk"),
        SS_NOTIFY,
        p0_x + 24,
        114,
        410,
        18,
        ID_LBL_KEEPALIVE,
    );
    state.page_0_controls.push(state.chk_keepalive);
    state.page_0_controls.push(l_ka);

    let l_ka_sec = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.keepalive_secs"), 0, p0_x, 144, 260, 20, 0);
    state.edit_keepalive = create_ctrl(
        "EDIT",
        &state.site.keepalive_secs.to_string(),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32,
        p0_x + 270,
        142,
        80,
        24,
        ID_EDIT_KEEPALIVE,
    );
    state.page_0_controls.push(l_ka_sec);
    state.page_0_controls.push(state.edit_keepalive);

    let l3 = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.ip_ver_label"), 0, p0_x, 184, p0_w, 20, 0);
    SendMessageW(
        l3,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_0_controls.push(l3);

    state.combo_ip_ver = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        210,
        260,
        160,
        ID_COMBO_IP_VER,
    );
    let ip_opts = [
        crate::ui::i18n::tf("ftp.adv.ip_ver.auto"),
        crate::ui::i18n::tf("ftp.adv.ip_ver.v4"),
        crate::ui::i18n::tf("ftp.adv.ip_ver.v6"),
    ];
    for opt in &ip_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_ip_ver,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    SendMessageW(
        state.combo_ip_ver,
        CB_SETCURSEL,
        WPARAM(state.site.ip_version as usize),
        LPARAM(0),
    );
    state.page_0_controls.push(state.combo_ip_ver);

    // SSH host-key verification (shown only for SFTP sites; hidden otherwise).
    let l_hk = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.ssh_host_key"), 0, p0_x, 256, p0_w, 20, 0);
    SendMessageW(
        l_hk,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.ssh_host_key_controls.push(l_hk);

    let l_hk_policy = create_ctrl(
        "STATIC",
        t("ftp.adv.hostkey.label"),
        0,
        p0_x,
        282,
        430,
        18,
        ID_LBL_HOST_KEY,
    );
    state.ssh_host_key_controls.push(l_hk_policy);
    state.combo_host_key = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        304,
        430,
        180,
        ID_COMBO_HOST_KEY,
    );
    for opt in [
        t("ftp.adv.hostkey.ask"),
        t("ftp.adv.hostkey.accept_new"),
        t("ftp.adv.hostkey.strict"),
    ] {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_host_key,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    let policy = if state.site.host_key_policy <= 2 {
        state.site.host_key_policy as usize
    } else {
        0
    };
    SendMessageW(state.combo_host_key, CB_SETCURSEL, WPARAM(policy), LPARAM(0));
    state.ssh_host_key_controls.push(state.combo_host_key);

    state.chk_user_known_hosts = create_ctrl(
        "BUTTON",
        "",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        p0_x,
        338,
        18,
        18,
        ID_CHK_USER_KNOWN_HOSTS,
    );
    let l_ukh = create_ctrl(
        "STATIC",
        t("ftp.adv.hostkey.use_user"),
        SS_NOTIFY,
        p0_x + 24,
        338,
        406,
        18,
        ID_LBL_USER_KNOWN_HOSTS,
    );
    state.ssh_host_key_controls.push(state.chk_user_known_hosts);
    state.ssh_host_key_controls.push(l_ukh);

    // Right Panel - Page 1: TLS/SSL
    let l_tls_title = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.tls_section"), 0, p0_x, 16, p0_w, 20, 0);
    SendMessageW(
        l_tls_title,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_1_controls.push(l_tls_title);

    let l_min_tls = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.min_tls"), 0, p0_x, 44, 380, 20, 0);
    state.combo_min_tls = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        68,
        320,
        160,
        ID_COMBO_MIN_TLS,
    );
    let min_tls_opts = [
        crate::ui::i18n::tf("ftp.adv.tls10_compat"),
        "TLS 1.1",
        crate::ui::i18n::tf("ftp.adv.tls12_default"),
        crate::ui::i18n::tf("ftp.adv.tls13_max"),
    ];
    for opt in &min_tls_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_min_tls,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    SendMessageW(
        state.combo_min_tls,
        CB_SETCURSEL,
        WPARAM(state.site.min_tls_version as usize),
        LPARAM(0),
    );
    state.page_1_controls.push(l_min_tls);
    state.page_1_controls.push(state.combo_min_tls);

    let l_max_tls = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.max_tls"), 0, p0_x, 104, 380, 20, 0);
    state.combo_max_tls = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        128,
        320,
        160,
        ID_COMBO_MAX_TLS,
    );
    let max_tls_opts = ["TLS 1.2", crate::ui::i18n::tf("ftp.adv.tls13_default")];
    for opt in &max_tls_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_max_tls,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    SendMessageW(
        state.combo_max_tls,
        CB_SETCURSEL,
        WPARAM(state.site.max_tls_version as usize),
        LPARAM(0),
    );
    state.page_1_controls.push(l_max_tls);
    state.page_1_controls.push(state.combo_max_tls);

    let l_tls_sec = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.tls_session_section"), 0, p0_x, 174, p0_w, 20, 0);
    SendMessageW(
        l_tls_sec,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_1_controls.push(l_tls_sec);

    state.chk_reuse_session = create_ctrl(
        "BUTTON",
        "",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        p0_x,
        202,
        18,
        18,
        ID_CHK_REUSE_SESSION,
    );
    let l_reuse = create_ctrl(
        "STATIC",
        crate::ui::i18n::tf("ftp.adv.reuse_tls"),
        SS_NOTIFY,
        p0_x + 24,
        202,
        410,
        18,
        ID_LBL_REUSE_SESSION,
    );
    state.page_1_controls.push(state.chk_reuse_session);
    state.page_1_controls.push(l_reuse);

    state.chk_untrusted = create_ctrl(
        "BUTTON",
        "",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        p0_x,
        232,
        18,
        18,
        ID_CHK_UNTRUSTED,
    );
    let l_untrusted = create_ctrl(
        "STATIC",
        t("mount.dialog.untrusted"),
        SS_NOTIFY,
        p0_x + 24,
        232,
        410,
        18,
        ID_LBL_UNTRUSTED,
    );
    state.page_1_controls.push(state.chk_untrusted);
    state.page_1_controls.push(l_untrusted);

    // Right Panel - Page 2: Environment
    let l_env_title = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.charset_section"), 0, p0_x, 16, p0_w, 20, 0);
    SendMessageW(
        l_env_title,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_2_controls.push(l_env_title);

    let l_charset = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.charset_label"), 0, p0_x, 44, 380, 20, 0);
    state.combo_charset = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        68,
        320,
        160,
        ID_COMBO_CHARSET,
    );
    let charset_opts = [
        crate::ui::i18n::tf("ftp.adv.charset.auto"),
        crate::ui::i18n::tf("ftp.adv.charset.utf8"),
        crate::ui::i18n::tf("ftp.adv.charset.ansi"),
        "ISO-8859-1 (Western Latin-1)",
        crate::ui::i18n::tf("ftp.adv.charset.cjk"),
    ];
    for opt in &charset_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_charset,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    let sel_cs = match state.site.charset_encoding.to_uppercase().as_str() {
        "AUTO" => 0,
        "UTF-8" | "UTF8" => 1,
        "ANSI" => 2,
        "ISO-8859-1" => 3,
        "GBK" | "BIG5" => 4,
        _ => 1,
    };
    SendMessageW(state.combo_charset, CB_SETCURSEL, WPARAM(sel_cs), LPARAM(0));
    state.page_2_controls.push(l_charset);
    state.page_2_controls.push(state.combo_charset);

    state.chk_cache_dir = create_ctrl(
        "BUTTON",
        "",
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        p0_x,
        112,
        18,
        18,
        ID_CHK_CACHE_DIR,
    );
    let l_cache = create_ctrl(
        "STATIC",
        crate::ui::i18n::tf("ftp.adv.cache_dir"),
        SS_NOTIFY,
        p0_x + 24,
        112,
        410,
        18,
        ID_LBL_CACHE_DIR,
    );
    state.page_2_controls.push(state.chk_cache_dir);
    state.page_2_controls.push(l_cache);

    let l_hint = create_ctrl(
        "STATIC",
        crate::ui::i18n::tf("ftp.adv.utf8_note"),
        0,
        p0_x,
        148,
        420,
        52,
        0,
    );
    state.page_2_controls.push(l_hint);

    // Right Panel - Page 3: Transfer
    let l_xfer_title = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.xfer_section"), 0, p0_x, 16, p0_w, 20, 0);
    SendMessageW(
        l_xfer_title,
        windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
        WPARAM(state.bold_font.0 as usize),
        LPARAM(1),
    );
    state.page_3_controls.push(l_xfer_title);

    let l_mode = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.xfer_mode_label"), 0, p0_x, 44, 380, 20, 0);
    state.combo_xfer_mode = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        68,
        320,
        160,
        ID_COMBO_XFER_MODE,
    );
    let xfer_opts = [
        crate::ui::i18n::tf("ftp.adv.xfer.binary"),
        crate::ui::i18n::tf("ftp.adv.xfer.ascii"),
    ];
    for opt in &xfer_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_xfer_mode,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    SendMessageW(
        state.combo_xfer_mode,
        CB_SETCURSEL,
        WPARAM(state.site.transfer_mode as usize),
        LPARAM(0),
    );
    state.page_3_controls.push(l_mode);
    state.page_3_controls.push(state.combo_xfer_mode);

    let l_buf = create_ctrl("STATIC", crate::ui::i18n::tf("ftp.adv.buffer_label"), 0, p0_x, 104, 380, 20, 0);
    state.combo_buffer_size = create_ctrl(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32
            | WS_VSCROLL.0
            | WS_TABSTOP.0
            | dark_controls::combo_owner_draw_bits(),
        p0_x,
        128,
        320,
        160,
        ID_COMBO_BUFFER_SIZE,
    );
    let buf_opts = [
        crate::ui::i18n::tf("ftp.adv.buf.64k"),
        "256 KB",
        crate::ui::i18n::tf("ftp.adv.buf.1m"),
        crate::ui::i18n::tf("ftp.adv.buf.4m"),
        crate::ui::i18n::tf("ftp.adv.buf.16m"),
    ];
    for opt in &buf_opts {
        let w = to_wide(opt);
        SendMessageW(
            state.combo_buffer_size,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
        );
    }
    let sel_buf = match state.site.buffer_size_kb {
        64 => 0,
        256 => 1,
        1024 => 2,
        4096 => 3,
        16384 => 4,
        _ => 2,
    };
    SendMessageW(
        state.combo_buffer_size,
        CB_SETCURSEL,
        WPARAM(sel_buf),
        LPARAM(0),
    );
    state.page_3_controls.push(l_buf);
    state.page_3_controls.push(state.combo_buffer_size);

    switch_page(state, 0);

    // Bottom Bar Buttons
    state.btn_ok = create_ctrl(
        "BUTTON",
        t("settings.btn.ok"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        444,
        416,
        98,
        32,
        ID_BTN_OK,
    );
    state.btn_cancel = create_ctrl(
        "BUTTON",
        t("settings.btn.cancel"),
        WS_TABSTOP.0 | (BS_OWNERDRAW as u32),
        552,
        416,
        98,
        32,
        ID_BTN_CANCEL,
    );

    {
        use crate::ui::accessibility::label_control;
        use crate::ui::i18n::tf;
        label_control(state.category_list, tf("ftp.adv.a11y.category"), "");
        label_control(state.edit_timeout, tf("ftp.adv.timeout_label"), "");
        label_control(state.chk_keepalive, tf("ftp.adv.keepalive_chk"), "");
        label_control(state.edit_keepalive, tf("ftp.adv.keepalive_secs"), "");
        label_control(state.combo_ip_ver, tf("ftp.adv.ip_ver_label"), "");
        label_control(state.combo_host_key, t("ftp.adv.hostkey.label"), "");
        label_control(state.chk_user_known_hosts, t("ftp.adv.hostkey.use_user"), "");
        label_control(state.combo_min_tls, tf("ftp.adv.min_tls"), "");
        label_control(state.combo_max_tls, tf("ftp.adv.max_tls"), "");
        label_control(state.chk_reuse_session, tf("ftp.adv.reuse_tls"), "");
        label_control(state.chk_untrusted, t("mount.dialog.untrusted"), "");
        label_control(state.combo_charset, tf("ftp.adv.charset_label"), "");
        label_control(state.chk_cache_dir, tf("ftp.adv.cache_dir"), "");
        label_control(state.combo_xfer_mode, tf("ftp.adv.xfer_mode_label"), "");
        label_control(state.combo_buffer_size, tf("ftp.adv.buffer_label"), "");
        label_control(state.btn_ok, t("settings.btn.ok"), "");
        label_control(state.btn_cancel, t("settings.btn.cancel"), "");
    }
}

unsafe fn switch_page(state: &FtpAdvState, page_idx: usize) {
    let pages = [
        &state.page_0_controls,
        &state.page_1_controls,
        &state.page_2_controls,
        &state.page_3_controls,
    ];

    for (i, page) in pages.iter().enumerate() {
        let show_cmd = if i == page_idx { SW_SHOW } else { SW_HIDE };
        for ctrl in *page {
            let _ = ShowWindow(*ctrl, show_cmd);
        }
    }

    let show_ssh = page_idx == 0 && state.site.protocol == "sftp";
    for ctrl in &state.ssh_host_key_controls {
        let _ = ShowWindow(*ctrl, if show_ssh { SW_SHOW } else { SW_HIDE });
        let _ = EnableWindow(*ctrl, show_ssh);
    }
}

unsafe fn draw_category_pill(state: &FtpAdvState, dis: &DRAWITEMSTRUCT) {
    if dis.hDC.is_invalid() || dis.itemID == u32::MAX {
        return;
    }
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let px = |dip: i32| -> i32 { (dip * state.dpi as i32) / 96 };

    FillRect(dis.hDC, &dis.rcItem, state.canvas_brush);

    if selected {
        let pill = RECT {
            left: dis.rcItem.left + px(4),
            top: dis.rcItem.top + px(2),
            right: dis.rcItem.right - px(4),
            bottom: dis.rcItem.bottom - px(2),
        };
        let pill_color = if state.is_dark {
            COLORREF(0x003A_3A3A)
        } else {
            COLORREF(0x00EA_EAEA)
        };
        let pill_brush = CreateSolidBrush(pill_color);
        let null_pen = GetStockObject(NULL_PEN);
        let prev_brush = SelectObject(dis.hDC, HGDIOBJ(pill_brush.0));
        let prev_pen = SelectObject(dis.hDC, null_pen);
        let _ = RoundRect(
            dis.hDC,
            pill.left,
            pill.top,
            pill.right,
            pill.bottom,
            px(6),
            px(6),
        );
        SelectObject(dis.hDC, prev_brush);
        SelectObject(dis.hDC, prev_pen);
        let _ = DeleteObject(HGDIOBJ(pill_brush.0));

        let bar = RECT {
            left: pill.left + px(2),
            top: pill.top + px(7),
            right: pill.left + px(5),
            bottom: pill.bottom - px(7),
        };
        FillRect(dis.hDC, &bar, state.accent_brush);
    }

    if let Some(key) = CATEGORY_LABEL_KEYS.get(dis.itemID as usize) {
        let label = crate::ui::i18n::tf(key);
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        let font = if selected { state.bold_font } else { state.font };
        let prev_font = SelectObject(dis.hDC, HGDIOBJ(font.0));
        SetBkMode(dis.hDC, TRANSPARENT);
        SetTextColor(dis.hDC, state.text_primary);
        let mut text_rc = RECT {
            left: dis.rcItem.left + px(16),
            top: dis.rcItem.top,
            right: dis.rcItem.right - px(8),
            bottom: dis.rcItem.bottom,
        };
        DrawTextW(
            dis.hDC,
            &mut wide,
            &mut text_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        SelectObject(dis.hDC, prev_font);
    }
}

unsafe fn handle_ftp_adv_dlg_msg(
    state_ptr: *mut FtpAdvState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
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
        dark_controls::WM_MEASURE_ITEM => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let measure = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
                if measure.CtlType.0 == dark_controls::ODT_COMBOBOX_TYPE {
                    measure.itemHeight = ((22 * state.dpi as i32) / 96) as u32;
                    return LRESULT(1);
                }
                if measure.CtlType.0 == ODT_LISTBOX_TYPE {
                    measure.itemHeight = ((34 * state.dpi as i32) / 96) as u32;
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
                if dis.CtlID as i32 == ID_CATEGORY_LIST {
                    draw_category_pill(state, dis);
                    return LRESULT(1);
                }
                let combo_colors = dark_controls::DarkControlColors {
                    sunken_brush: state.sunken_brush,
                    selection_brush: state.accent_brush,
                    text: state.text_primary,
                    text_disabled: state.muted_color,
                    selection_text: state.selection_text,
                };
                if dark_controls::draw_combo_item(dis, &combo_colors, state.font) {
                    return LRESULT(1);
                }
                let enabled = (dis.itemState.0 & ODS_DISABLED.0) == 0;
                match dis.CtlID as i32 {
                    ID_CHK_KEEPALIVE => {
                        dark_controls::draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            state.keepalive_checked,
                            enabled,
                            state.is_dark,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_USER_KNOWN_HOSTS => {
                        dark_controls::draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            state.user_known_hosts_checked,
                            enabled,
                            state.is_dark,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_REUSE_SESSION => {
                        dark_controls::draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            state.reuse_session_checked,
                            enabled,
                            state.is_dark,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_UNTRUSTED => {
                        dark_controls::draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            state.untrusted_checked,
                            enabled,
                            state.is_dark,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_CACHE_DIR => {
                        dark_controls::draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            state.cache_dir_checked,
                            enabled,
                            state.is_dark,
                        );
                        return LRESULT(1);
                    }
                    _ => {}
                }
                let (txt, accent) = match dis.CtlID as i32 {
                    ID_BTN_OK => (t("settings.btn.ok"), true),
                    ID_BTN_CANCEL => (t("settings.btn.cancel"), false),
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                };
                let is_pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
                let font = if accent { state.bold_font } else { state.font };
                draw_fluent_button(
                    dis.hDC,
                    &dis.rcItem,
                    txt,
                    accent,
                    is_pressed,
                    !enabled,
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
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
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
        WM_CTLCOLORLISTBOX => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let dc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetBkColor(dc, state.canvas_color);
                SetTextColor(dc, state.text_primary);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            let _ = hwnd;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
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

            match id {
                ID_CATEGORY_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(state.category_list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 {
                        switch_page(state, sel as usize);
                    }
                }
                ID_CHK_KEEPALIVE | ID_LBL_KEEPALIVE if notify == CLICKED_NOTIFICATION => {
                    state.keepalive_checked = !state.keepalive_checked;
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        state.chk_keepalive,
                        None,
                        false,
                    );
                }
                ID_CHK_REUSE_SESSION | ID_LBL_REUSE_SESSION if notify == CLICKED_NOTIFICATION => {
                    state.reuse_session_checked = !state.reuse_session_checked;
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        state.chk_reuse_session,
                        None,
                        false,
                    );
                }
                ID_CHK_UNTRUSTED | ID_LBL_UNTRUSTED if notify == CLICKED_NOTIFICATION => {
                    state.untrusted_checked = !state.untrusted_checked;
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        state.chk_untrusted,
                        None,
                        false,
                    );
                }
                ID_CHK_CACHE_DIR | ID_LBL_CACHE_DIR if notify == CLICKED_NOTIFICATION => {
                    state.cache_dir_checked = !state.cache_dir_checked;
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        state.chk_cache_dir,
                        None,
                        false,
                    );
                }
                ID_CHK_USER_KNOWN_HOSTS | ID_LBL_USER_KNOWN_HOSTS
                    if notify == CLICKED_NOTIFICATION =>
                {
                    if state.site.protocol == "sftp" {
                        state.user_known_hosts_checked = !state.user_known_hosts_checked;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                            state.chk_user_known_hosts,
                            None,
                            false,
                        );
                    }
                }
                ID_BTN_OK => {
                    state.site.timeout_secs =
                        get_text(state.edit_timeout).trim().parse().unwrap_or(30);
                    state.site.keepalive_enabled = state.keepalive_checked;
                    state.site.keepalive_secs =
                        get_text(state.edit_keepalive).trim().parse().unwrap_or(30);
                    state.site.ip_version =
                        SendMessageW(state.combo_ip_ver, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                            .0
                            .max(0) as u8;
                    state.site.host_key_policy =
                        SendMessageW(state.combo_host_key, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                            .0
                            .clamp(0, 2) as u8;
                    state.site.use_user_known_hosts = state.user_known_hosts_checked;

                    state.site.min_tls_version =
                        SendMessageW(state.combo_min_tls, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                            .0
                            .max(0) as u8;
                    state.site.max_tls_version =
                        SendMessageW(state.combo_max_tls, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                            .0
                            .max(0) as u8;
                    state.site.reuse_tls_session = state.reuse_session_checked;
                    state.site.accept_untrusted_certs = state.untrusted_checked;

                    let cs_sel =
                        SendMessageW(state.combo_charset, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    state.site.charset_encoding = match cs_sel {
                        0 => "Auto".to_string(),
                        1 => "UTF-8".to_string(),
                        2 => "ANSI".to_string(),
                        3 => "ISO-8859-1".to_string(),
                        4 => "GBK".to_string(),
                        _ => "UTF-8".to_string(),
                    };
                    state.site.cache_directory = state.cache_dir_checked;

                    state.site.transfer_mode =
                        SendMessageW(state.combo_xfer_mode, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                            .0
                            .max(0) as u8;
                    let buf_sel =
                        SendMessageW(state.combo_buffer_size, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    state.site.buffer_size_kb = match buf_sel {
                        0 => 64,
                        1 => 256,
                        2 => 1024,
                        3 => 4096,
                        4 => 16384,
                        _ => 1024,
                    };

                    state.saved = true;
                    let _ = DestroyWindow(hwnd);
                }
                ID_BTN_CANCEL | 2 => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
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
