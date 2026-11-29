//! Quick-Mount dialog for adding a transient or saved remote/UNC mount from the sidebar.
//!
//! Uses the canonical protocol list, visibility rules, and Fluent dark controls shared with
//! the integrated Remote Sites workspace.

use crate::core::remote::credentials::{encrypt_password, FtpSite};
use crate::ui::dark_controls::{self, set_window_theme, DarkControlColors, ODT_COMBOBOX_TYPE, WM_MEASURE_ITEM};
use crate::ui::i18n::t;
use crate::ui::remote_protocol_ui::{
    default_port_for, index_to_protocol, is_default_or_empty_port, protocol_label,
    protocol_uses_tls, ProtocolFieldVisibility, ALL_PROTOCOLS,
};
use crate::ui::theme::{self, ColorToken};
use std::ffi::c_void;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, HBRUSH, HFONT, HGDIOBJ, HDC,
    InvalidateRect, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowTextLengthW,
    GetWindowTextW, SendMessageW, SetWindowTextW, ShowWindow, BS_OWNERDRAW, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, EN_CHANGE, ES_AUTOHSCROLL,
    ES_PASSWORD, SW_HIDE, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_GETOBJECT,
    WM_SETFONT, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const SS_NOTIFY: u32 = 0x0100;

const ID_PROTO: i32 = 3001;
const ID_NAME: i32 = 3002;
const ID_HOST: i32 = 3003;
const ID_PORT: i32 = 3004;
const ID_USER: i32 = 3005;
const ID_PASS: i32 = 3006;
const ID_PATH: i32 = 3007;
const ID_PASSIVE: i32 = 3008;
const ID_UNTRUSTED: i32 = 3010;
const ID_SAVE_SITE: i32 = 3011;
const ID_DISCOVER_SMB: i32 = 3018;
const WM_SMB_DISCOVERED: u32 = 0x8000 + 42;
const ID_CONNECT: i32 = 3012;
const ID_CANCEL: i32 = 3013;
const ID_PASS_EYE: i32 = 3014;
const ID_LBL_PASSIVE: i32 = 3015;
const ID_LBL_UNTRUSTED: i32 = 3016;
const ID_LBL_SAVE_SITE: i32 = 3017;

const EM_SETPASSWORDCHAR_MSG: u32 = 0x00CC;

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        ((color.rgb >> 16) & 0xFF)
            | (((color.rgb >> 8) & 0xFF) << 8)
            | ((color.rgb & 0xFF) << 16),
    )
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn get_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let read = GetWindowTextW(hwnd, &mut buf);
    if read <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..read as usize])
}

unsafe fn set_text(hwnd: HWND, text: &str) {
    let wide = to_wide(text);
    let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(wide.as_ptr()));
}

unsafe fn set_visible(hwnd: HWND, visible: bool) {
    if !hwnd.is_invalid() {
        let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

struct MountDialogState {
    dark: bool,
    dpi: u32,
    canvas_brush: HBRUSH,
    edit_brush: HBRUSH,
    accent_brush: HBRUSH,
    canvas_color: COLORREF,
    edit_color: COLORREF,
    text_color: COLORREF,
    muted_color: COLORREF,
    selection_text_color: COLORREF,
    font: HFONT,
    bold_font: HFONT,
    proto_combo: HWND,
    name_edit: HWND,
    lbl_host: HWND,
    host_edit: HWND,
    discover_btn: HWND,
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
    untrusted_chk: HWND,
    lbl_untrusted: HWND,
    save_chk: HWND,
    lbl_save: HWND,
    status_lbl: HWND,
    connect_btn: HWND,
    cancel_btn: HWND,
    saved_list: HWND,
    saved_sites: Vec<FtpSite>,
    passive_checked: bool,
    untrusted_checked: bool,
    save_checked: bool,
    show_password: bool,
    port_manually_edited: bool,
    suppress_port_track: bool,
    discovering: bool,
    discover_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    result: Option<(FtpSite, bool)>,
    done: bool,
}

unsafe fn set_port_auto(state: &mut MountDialogState, port_str: &str) {
    state.suppress_port_track = true;
    set_text(state.port_edit, port_str);
    state.suppress_port_track = false;
}

unsafe fn update_protocol_ui(state: &MountDialogState) {
    let idx = SendMessageW(state.proto_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0.max(0) as usize;
    let proto = index_to_protocol(idx);
    let vis = ProtocolFieldVisibility::for_protocol(proto);
    let pro_ok = !vis.requires_pro || crate::platform::license::is_pro_active();
    let s = |v: i32| -> i32 { (v * state.dpi as i32) / 96 };
    let move_ctl = |ctl: HWND, x: i32, y: i32, w: i32, h: i32| {
        if !ctl.is_invalid() {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                ctl,
                None,
                s(x),
                s(y),
                s(w),
                s(h),
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
        }
    };

    for ctl in [
        state.lbl_host,
        state.host_edit,
        state.discover_btn,
        state.lbl_port,
        state.port_edit,
    ] {
        let _ = EnableWindow(ctl, vis.show_host_port);
        set_visible(ctl, vis.show_host_port);
    }
    for ctl in [
        state.lbl_user,
        state.user_edit,
        state.lbl_pass,
        state.pass_edit,
        state.btn_pass_eye,
    ] {
        let _ = EnableWindow(ctl, vis.show_credentials);
        set_visible(ctl, vis.show_credentials);
    }
    for ctl in [state.passive_chk, state.lbl_passive] {
        let _ = EnableWindow(ctl, vis.show_passive);
        set_visible(ctl, vis.show_passive);
    }
    for ctl in [state.untrusted_chk, state.lbl_untrusted] {
        let _ = EnableWindow(ctl, vis.show_untrusted_cert);
        set_visible(ctl, vis.show_untrusted_cert);
    }

    // Dynamic vertical reflow: collapse hidden fields (e.g. UNC mode) so there is zero empty gap!
    let mut row_y = 188;
    if vis.show_host_port {
        move_ctl(state.lbl_host, 18, row_y + 3, 92, 20);
        move_ctl(state.host_edit, 114, row_y, 150, 24);
        move_ctl(state.discover_btn, 270, row_y, 44, 24);
        move_ctl(state.lbl_port, 322, row_y + 3, 60, 20);
        move_ctl(state.port_edit, 386, row_y, 82, 24);
        row_y += 32;
    }
    if vis.show_credentials {
        move_ctl(state.lbl_user, 18, row_y + 3, 92, 20);
        move_ctl(state.user_edit, 114, row_y, 354, 24);
        row_y += 32;
        move_ctl(state.lbl_pass, 18, row_y + 3, 92, 20);
        move_ctl(state.pass_edit, 114, row_y, 322, 24);
        move_ctl(state.btn_pass_eye, 440, row_y, 28, 24);
        row_y += 32;
    }
    move_ctl(state.lbl_path, 18, row_y + 3, 92, 20);
    move_ctl(state.path_edit, 114, row_y, 354, 24);
    row_y += 34;

    if vis.show_passive {
        move_ctl(state.passive_chk, 114, row_y + 2, 18, 18);
        move_ctl(state.lbl_passive, 138, row_y + 2, 170, 20);
        move_ctl(state.save_chk, 296, row_y + 2, 18, 18);
        move_ctl(state.lbl_save, 320, row_y + 2, 150, 20);
    } else {
        move_ctl(state.save_chk, 114, row_y + 2, 18, 18);
        move_ctl(state.lbl_save, 138, row_y + 2, 200, 20);
    }
    row_y += 28;
    if vis.show_untrusted_cert {
        move_ctl(state.untrusted_chk, 114, row_y + 2, 18, 18);
        move_ctl(state.lbl_untrusted, 138, row_y + 2, 340, 20);
        row_y += 28;
    }
    move_ctl(state.status_lbl, 18, row_y, 450, 32);
    row_y += 38;
    move_ctl(state.connect_btn, 276, row_y, 92, 30);
    move_ctl(state.cancel_btn, 376, row_y, 92, 30);

    let path_label = if proto == "nfs" {
        t("ftp.nfs.export_path")
    } else {
        t("ftp.remote_path")
    };
    set_text(state.lbl_path, path_label);
    crate::ui::accessibility::label_control(state.path_edit, path_label, "");

    let _ = EnableWindow(state.connect_btn, pro_ok);
    let _ = InvalidateRect(state.connect_btn, None, false);

    if !pro_ok {
        set_text(state.status_lbl, t("ftp.status.pro_required"));
    } else if proto == "unc" {
        set_text(state.status_lbl, t("mount.dialog.unc_hint"));
    } else if proto == "sftp" {
        set_text(state.status_lbl, t("ftp.status.sftp_ready"));
    } else if proto == "nfs" {
        set_text(state.status_lbl, t("ftp.status.nfs_ready"));
    } else {
        set_text(state.status_lbl, "");
    }
}

unsafe fn handle_mount_dlg_msg(
    state: &mut MountDialogState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            if !state.canvas_brush.is_invalid() {
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                FillRect(HDC(wparam.0 as *mut c_void), &client, state.canvas_brush);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MEASURE_ITEM => {
            let measure = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
            if measure.CtlType.0 == ODT_COMBOBOX_TYPE {
                measure.itemHeight = ((22 * state.dpi.max(96) as i32) / 96) as u32;
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let combo_colors = DarkControlColors {
                sunken_brush: state.edit_brush,
                selection_brush: state.accent_brush,
                text: state.text_color,
                text_disabled: state.muted_color,
                selection_text: state.selection_text_color,
            };
            if dark_controls::draw_combo_item(dis, &combo_colors, state.font) {
                return LRESULT(1);
            }
            let id = dis.CtlID as i32;
            match id {
                ID_PASSIVE | ID_UNTRUSTED | ID_SAVE_SITE => {
                    let checked = match id {
                        ID_PASSIVE => state.passive_checked,
                        ID_UNTRUSTED => state.untrusted_checked,
                        _ => state.save_checked,
                    };
                    let enabled = (dis.itemState.0 & ODS_DISABLED.0) == 0;
                    dark_controls::draw_fluent_checkbox(
                        dis.hDC,
                        &dis.rcItem,
                        checked,
                        enabled,
                        state.dark,
                    );
                    return LRESULT(1);
                }
                ID_PASS_EYE | ID_CONNECT | ID_CANCEL | ID_DISCOVER_SMB => {
                    let (label, accent) = match id {
                        ID_PASS_EYE => (if state.show_password { "🔒" } else { "👁" }, false),
                        ID_CONNECT => (t("mount.dialog.connect"), true),
                        ID_DISCOVER_SMB => (t("mount.discover"), false),
                        _ => (t("settings.btn.cancel"), false),
                    };
                    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
                    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
                    let font = if accent { state.bold_font } else { state.font };
                    theme::draw_fluent_button(
                        dis.hDC,
                        &dis.rcItem,
                        label,
                        accent,
                        pressed,
                        disabled,
                        state.dark,
                        font,
                    );
                    return LRESULT(1);
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_CTLCOLORSTATIC => {
            if !state.canvas_brush.is_invalid() {
                let hdc = HDC(wparam.0 as *mut c_void);
                let ctrl = HWND(lparam.0 as *mut c_void);
                SetBkMode(hdc, TRANSPARENT);
                let text_col = if ctrl == state.status_lbl {
                    state.muted_color
                } else {
                    state.text_color
                };
                SetTextColor(hdc, text_col);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            if !state.canvas_brush.is_invalid() {
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            if !state.edit_brush.is_invalid() {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetBkColor(hdc, state.edit_color);
                SetTextColor(hdc, state.text_color);
                return LRESULT(state.edit_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SMB_DISCOVERED => {
            if lparam.0 != 0 {
                // SAFETY: the worker posted a Box<Vec<SmbHost>> and transfers ownership once.
                let hosts = *unsafe {
                    Box::from_raw(lparam.0 as *mut Vec<crate::platform::smb_discovery::SmbHost>)
                };
                state.discovering = false;
                if hosts.is_empty() {
                    set_text(state.status_lbl, t("menu.tools.discover_smb_empty"));
                } else if hosts.len() == 1 {
                    let chosen = &hosts[0];
                    set_text(state.host_edit, &chosen.address);
                    if chosen.port != 0 && chosen.port != 445 {
                        set_port_auto(state, &chosen.port.to_string());
                    }
                    set_text(
                        state.status_lbl,
                        &format!("{} ({})", chosen.name, chosen.address),
                    );
                } else {
                    let items: Vec<String> = hosts
                        .iter()
                        .map(|h| format!("{} ({})", h.name, h.address))
                        .collect();
                    let spec = crate::ui::fluent_dialog::FluentFormSpec::new(t("mount.discover"))
                        .width_dip(440)
                        .field(crate::ui::fluent_dialog::FluentField::list(
                            "host",
                            t("mount.discover"),
                            items,
                            Some(0),
                            140,
                        ))
                        .button(t("settings.btn.cancel"), false)
                        .button(t("settings.btn.ok"), true);
                    if let Some(res) = crate::ui::fluent_dialog::show_fluent_form(
                        hwnd,
                        &spec,
                        state.dark,
                        state.dpi,
                    ) {
                        if res.button_index == 1 {
                            if let Some(idx) = res.index("host") {
                                if let Some(chosen) = hosts.get(idx) {
                                    set_text(state.host_edit, &chosen.address);
                                    if chosen.port != 0 && chosen.port != 445 {
                                        set_port_auto(state, &chosen.port.to_string());
                                    }
                                    set_text(
                                        state.status_lbl,
                                        &format!("{} ({})", chosen.name, chosen.address),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let notif = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == ID_DISCOVER_SMB && notif == 0 {
                if state.discovering {
                    state
                        .discover_cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    state.discovering = false;
                    set_text(state.status_lbl, t("settings.btn.cancel"));
                    return LRESULT(0);
                }
                state.discovering = true;
                state.discover_cancel =
                    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                set_text(state.status_lbl, &format!("{}…", t("mount.discover")));
                let cancel = std::sync::Arc::clone(&state.discover_cancel);
                let hwnd_raw = hwnd.0 as isize;
                std::thread::spawn(move || {
                    let hosts = crate::platform::smb_discovery::discover_smb_hosts_cancellable(
                        std::time::Duration::from_secs(2),
                        &cancel,
                    );
                    let ptr = Box::into_raw(Box::new(hosts));
                    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
                    unsafe {
                        if windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            hwnd,
                            WM_SMB_DISCOVERED,
                            WPARAM(0),
                            LPARAM(ptr as isize),
                        )
                        .is_err()
                        {
                            drop(Box::from_raw(ptr));
                        }
                    }
                });
                return LRESULT(0);
            }
            if id == ID_PORT && notif == EN_CHANGE {
                if !state.suppress_port_track {
                    state.port_manually_edited = true;
                }
                return LRESULT(0);
            }
            if id == ID_PROTO && notif == CBN_SELCHANGE {
                let idx = SendMessageW(state.proto_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                    .0
                    .max(0) as usize;
                let proto = index_to_protocol(idx);
                let cur_port = get_text(state.port_edit);
                if !state.port_manually_edited || is_default_or_empty_port(&cur_port) {
                    let port = default_port_for(proto);
                    let port_txt = if port == 0 {
                        String::new()
                    } else {
                        port.to_string()
                    };
                    set_port_auto(state, &port_txt);
                    state.port_manually_edited = false;
                }
                update_protocol_ui(state);
                return LRESULT(0);
            }
            if id == ID_PASS_EYE {
                state.show_password = !state.show_password;
                let ch = if state.show_password { 0 } else { 0x25CF };
                SendMessageW(state.pass_edit, EM_SETPASSWORDCHAR_MSG, WPARAM(ch), LPARAM(0));
                let _ = InvalidateRect(state.pass_edit, None, true);
                let _ = InvalidateRect(state.btn_pass_eye, None, false);
                return LRESULT(0);
            }
            if (id == ID_PASSIVE || id == ID_LBL_PASSIVE) && notif == 0 {
                state.passive_checked = !state.passive_checked;
                let _ = InvalidateRect(state.passive_chk, None, false);
                return LRESULT(0);
            }
            if (id == ID_UNTRUSTED || id == ID_LBL_UNTRUSTED) && notif == 0 {
                state.untrusted_checked = !state.untrusted_checked;
                let _ = InvalidateRect(state.untrusted_chk, None, false);
                return LRESULT(0);
            }
            if (id == ID_SAVE_SITE || id == ID_LBL_SAVE_SITE) && notif == 0 {
                state.save_checked = !state.save_checked;
                let _ = InvalidateRect(state.save_chk, None, false);
                return LRESULT(0);
            }
            if id == 230 && notif == 1 {
                let sel = SendMessageW(state.saved_list, 0x0188, WPARAM(0), LPARAM(0)).0;
                if sel >= 0 {
                    if let Some(site) = state.saved_sites.get(sel as usize).cloned() {
                        let p_idx = ALL_PROTOCOLS
                            .iter()
                            .position(|p| p.eq_ignore_ascii_case(&site.protocol))
                            .unwrap_or(0);
                        SendMessageW(state.proto_combo, CB_SETCURSEL, WPARAM(p_idx), LPARAM(0));
                        set_text(state.name_edit, &site.name);
                        set_text(state.host_edit, &site.host);
                        set_port_auto(state, &site.port.to_string());
                        set_text(state.user_edit, &site.user);
                        set_text(state.path_edit, &site.remote_path);
                        state.passive_checked = site.passive;
                        state.untrusted_checked = site.accept_untrusted_certs;
                        update_protocol_ui(state);
                        let _ = InvalidateRect(hwnd, None, true);
                    }
                }
                return LRESULT(0);
            }
            if id == ID_CONNECT {
                let idx = SendMessageW(state.proto_combo, CB_GETCURSEL, WPARAM(0), LPARAM(0))
                    .0
                    .max(0) as usize;
                let proto = index_to_protocol(idx);
                let vis = ProtocolFieldVisibility::for_protocol(proto);
                let name = get_text(state.name_edit).trim().to_string();
                let host = get_text(state.host_edit).trim().to_string();
                let port = get_text(state.port_edit)
                    .trim()
                    .parse::<u16>()
                    .unwrap_or_else(|_| default_port_for(proto));
                let user = get_text(state.user_edit).trim().to_string();
                let pass = get_text(state.pass_edit);
                let path = get_text(state.path_edit).trim().to_string();
                let passive = if vis.show_passive {
                    state.passive_checked
                } else {
                    false
                };
                let use_ssl = protocol_uses_tls(proto);
                let accept_untrusted_certs = if vis.show_untrusted_cert {
                    state.untrusted_checked
                } else {
                    false
                };
                let save_site = state.save_checked;

                if proto == "unc" {
                    if !path.starts_with("\\\\") {
                        let _ = crate::ui::fluent_dialog::show_message_themed(
                            hwnd,
                            t("mount.dialog.title"),
                            t("mount.dialog.unc_hint"),
                            state.dark,
                        );
                        return LRESULT(0);
                    }
                } else if host.is_empty() {
                    let _ = crate::ui::fluent_dialog::show_message_themed(
                        hwnd,
                        t("mount.dialog.title"),
                        t("ftp.host"),
                        state.dark,
                    );
                    return LRESULT(0);
                }

                let encrypted_password = if pass.is_empty() || !vis.show_credentials {
                    String::new()
                } else {
                    encrypt_password(&pass).unwrap_or_default()
                };
                let site = FtpSite {
                    name: if name.is_empty() {
                        if proto == "unc" {
                            path.clone()
                        } else {
                            host.clone()
                        }
                    } else {
                        name
                    },
                    protocol: proto.to_string(),
                    host,
                    port,
                    user: if vis.show_credentials {
                        user
                    } else {
                        String::new()
                    },
                    encrypted_password,
                    remote_path: if path.is_empty() {
                        "/".to_string()
                    } else {
                        path
                    },
                    passive,
                    use_ssl,
                    accept_untrusted_certs,
                    host_key_policy: 0,
                    use_user_known_hosts: true,
                    ..FtpSite::default()
                };
                state.result = Some((site, save_site));
                state.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            if id == ID_CANCEL || id == 2 {
                state.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            state.done = true;
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            state.done = true;
            state
                .discover_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            if !state.canvas_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.canvas_brush.0));
                state.canvas_brush = HBRUSH::default();
            }
            if !state.edit_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.edit_brush.0));
                state.edit_brush = HBRUSH::default();
            }
            if !state.accent_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.accent_brush.0));
                state.accent_brush = HBRUSH::default();
            }
            if !state.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.font.0));
                state.font = HFONT::default();
            }
            if !state.bold_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.bold_font.0));
                state.bold_font = HFONT::default();
            }
            // Wake the modal loop cleanly.
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Shows the Quick Mount dialog modally and returns `Some((site, save_as_site))` if confirmed.
pub fn show_mount_dialog(parent: HWND, is_dark: bool, dpi: u32) -> Option<(FtpSite, bool)> {
    let eff_dpi = if dpi == 0 { 96 } else { dpi };
    let scale = eff_dpi as f32 / 96.0;
    let s = |v: i32| ((v as f32) * scale).round() as i32;

    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };

    let font = unsafe {
        CreateFontW(
            -s(13),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            0,
            0,
            0,
            5,
            0,
            w!("Segoe UI"),
        )
    };
    let bold_font = unsafe {
        CreateFontW(
            -s(13),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            0,
            0,
            0,
            5,
            0,
            w!("Segoe UI"),
        )
    };

    let mut state = Box::new(MountDialogState {
        dark: is_dark,
        dpi: eff_dpi,
        canvas_brush: HBRUSH::default(),
        edit_brush: HBRUSH::default(),
        accent_brush: HBRUSH::default(),
        canvas_color: COLORREF(0),
        edit_color: COLORREF(0),
        text_color: COLORREF(0),
        muted_color: COLORREF(0),
        selection_text_color: COLORREF(0),
        font,
        bold_font,
        proto_combo: HWND::default(),
        name_edit: HWND::default(),
        lbl_host: HWND::default(),
        host_edit: HWND::default(),
        discover_btn: HWND::default(),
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
        untrusted_chk: HWND::default(),
        lbl_untrusted: HWND::default(),
        save_chk: HWND::default(),
        lbl_save: HWND::default(),
        status_lbl: HWND::default(),
        connect_btn: HWND::default(),
        cancel_btn: HWND::default(),
        saved_list: HWND::default(),
        saved_sites: crate::core::remote::credentials::load_sites(),
        passive_checked: true,
        untrusted_checked: false,
        save_checked: false,
        show_password: false,
        port_manually_edited: false,
        suppress_port_track: false,
        discovering: false,
        discover_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        result: None,
        done: false,
    });

    let _backdrop = dark_controls::show_modal_backdrop(parent, is_dark);

    let state_ptr: *mut MountDialogState = &mut *state;
    crate::ui::fluent_dialog::run_fluent_modal(
        parent,
        t("mount.dialog.title"),
        484,
        492,
        is_dark,
        eff_dpi,
        |hwnd, _theme| unsafe {
            let state = &mut *state_ptr;
            let pal = if state.dark {
                theme::make_dark_palette()
            } else {
                theme::make_light_palette()
            };
            state.canvas_color = to_color_ref(pal.colors[ColorToken::Canvas as usize]);
            state.edit_color = to_color_ref(pal.colors[ColorToken::SurfaceSunken as usize]);
            state.text_color = to_color_ref(pal.colors[ColorToken::TextPrimary as usize]);
            state.muted_color = to_color_ref(pal.colors[ColorToken::TextSecondary as usize]);
            state.selection_text_color = to_color_ref(pal.colors[ColorToken::TextOnAccent as usize]);
            state.canvas_brush = CreateSolidBrush(state.canvas_color);
            state.edit_brush = CreateSolidBrush(state.edit_color);
            state.accent_brush = CreateSolidBrush(to_color_ref(pal.colors[ColorToken::Accent as usize]));
        let mk_lbl = |text: &str, lx: i32, ly: i32, lw: i32, id: i32, extra_style: u32| {
            let tw = to_wide(text);
            let menu = windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize as *mut c_void);
            let h = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR::from_raw(tw.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(extra_style),
                s(lx),
                s(ly + 3),
                s(lw),
                s(20),
                Some(&hwnd),
                if id != 0 { Some(&menu) } else { None },
                Some(&instance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            h
        };
        let mk_edit = |id: i32, ex: i32, ey: i32, ew: i32, extra_style: u32| {
            let h = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        ES_AUTOHSCROLL as u32 | extra_style,
                    ),
                s(ex),
                s(ey),
                s(ew),
                s(24),
                Some(&hwnd),
                Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(&instance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            set_window_theme(h, if is_dark { Some("DarkMode_Explorer") } else { None });
            h
        };
        let mk_chk = |chk_id: i32, lbl_id: i32, text: &str, cx: i32, cy: i32, lw: i32| {
            let chk = CreateWindowExW(
                Default::default(),
                w!("BUTTON"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
                s(cx),
                s(cy + 2),
                s(18),
                s(18),
                Some(&hwnd),
                Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                    chk_id as isize as *mut c_void,
                )),
                Some(&instance),
                None,
            )
            .unwrap_or_default();
            let tw = to_wide(text);
            let lbl = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR::from_raw(tw.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOTIFY),
                s(cx + 24),
                s(cy + 2),
                s(lw),
                s(20),
                Some(&hwnd),
                Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                    lbl_id as isize as *mut c_void,
                )),
                Some(&instance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(lbl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            (chk, lbl)
        };

        // Auto-shown current mounts & saved sites list at the top
        mk_lbl(crate::ui::i18n::tf("mount.saved_list_label"), 18, 12, 440, 0, 0);
        state.saved_list = CreateWindowExW(
            Default::default(),
            w!("LISTBOX"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x0001 | 0x0100),
            s(18),
            s(34),
            s(450),
            s(78),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                230isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(state.saved_list, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        set_window_theme(state.saved_list, if is_dark { Some("DarkMode_Explorer") } else { None });
        if state.saved_sites.is_empty() {
            let empty_w = to_wide(crate::ui::i18n::tf("mount.saved_list_empty"));
            SendMessageW(state.saved_list, 0x0180, WPARAM(0), LPARAM(empty_w.as_ptr() as isize));
        } else {
            for site in &state.saved_sites {
                let row = format!(
                    "[{}] {}  —  {}:{}{}",
                    site.protocol.to_ascii_uppercase(),
                    site.name,
                    site.host,
                    site.port,
                    if site.remote_path.is_empty() { "/" } else { &site.remote_path }
                );
                let row_w = to_wide(&row);
                SendMessageW(state.saved_list, 0x0180, WPARAM(0), LPARAM(row_w.as_ptr() as isize));
            }
        }

        let mut row_y = 122;
        mk_lbl(t("ftp.label.protocol"), 18, row_y, 92, 0, 0);
        state.proto_combo = CreateWindowExW(
            Default::default(),
            w!("COMBOBOX"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_VSCROLL
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    CBS_DROPDOWNLIST as u32 | dark_controls::combo_owner_draw_bits(),
                ),
            s(114),
            s(row_y),
            s(354),
            s(220),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_PROTO as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(
            state.proto_combo,
            WM_SETFONT,
            WPARAM(font.0 as usize),
            LPARAM(1),
        );
        dark_controls::disable_theming(state.proto_combo);
        dark_controls::set_combo_item_height(state.proto_combo, s(22));
        dark_controls::subclass_dark_combo(state.proto_combo, is_dark);
        for p in ALL_PROTOCOLS {
            let lw = to_wide(protocol_label(p));
            SendMessageW(
                state.proto_combo,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(lw.as_ptr() as isize),
            );
        }
        SendMessageW(state.proto_combo, CB_SETCURSEL, WPARAM(0), LPARAM(0));

        row_y += 34;
        mk_lbl(t("ftp.site_name"), 18, row_y, 92, 0, 0);
        state.name_edit = mk_edit(ID_NAME, 114, row_y, 354, 0);

        row_y += 32;
        state.lbl_host = mk_lbl(t("ftp.host"), 18, row_y, 92, 0, 0);
        state.host_edit = mk_edit(ID_HOST, 114, row_y, 150, 0);
        let smb_w = to_wide(t("mount.discover"));
        state.discover_btn = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            PCWSTR::from_raw(smb_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(270),
            s(row_y),
            s(44),
            s(24),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_DISCOVER_SMB as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        state.lbl_port = mk_lbl(t("ftp.port"), 322, row_y, 60, 0, 0);
        state.port_edit = mk_edit(ID_PORT, 386, row_y, 82, 0);
        set_port_auto(state, "21");

        row_y += 32;
        state.lbl_user = mk_lbl(t("ftp.user"), 18, row_y, 92, 0, 0);
        state.user_edit = mk_edit(ID_USER, 114, row_y, 354, 0);

        row_y += 32;
        state.lbl_pass = mk_lbl(t("ftp.password"), 18, row_y, 92, 0, 0);
        state.pass_edit = mk_edit(ID_PASS, 114, row_y, 322, ES_PASSWORD as u32);
        state.btn_pass_eye = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(440),
            s(row_y),
            s(28),
            s(24),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_PASS_EYE as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();

        row_y += 32;
        state.lbl_path = mk_lbl(t("ftp.remote_path"), 18, row_y, 92, 0, 0);
        state.path_edit = mk_edit(ID_PATH, 114, row_y, 354, 0);
        set_text(state.path_edit, "/");

        row_y += 34;
        let (p_chk, p_lbl) = mk_chk(ID_PASSIVE, ID_LBL_PASSIVE, t("ftp.passive"), 114, row_y, 170);
        state.passive_chk = p_chk;
        state.lbl_passive = p_lbl;
        let (s_chk, s_lbl) = mk_chk(
            ID_SAVE_SITE,
            ID_LBL_SAVE_SITE,
            t("mount.dialog.save_site"),
            296,
            row_y,
            170,
        );
        state.save_chk = s_chk;
        state.lbl_save = s_lbl;

        row_y += 28;
        let (u_chk, u_lbl) = mk_chk(
            ID_UNTRUSTED,
            ID_LBL_UNTRUSTED,
            t("mount.dialog.untrusted"),
            114,
            row_y,
            340,
        );
        state.untrusted_chk = u_chk;
        state.lbl_untrusted = u_lbl;

        row_y += 30;
        state.status_lbl = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE,
            s(18),
            s(row_y),
            s(450),
            s(32),
            Some(&hwnd),
            None,
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(
            state.status_lbl,
            WM_SETFONT,
            WPARAM(font.0 as usize),
            LPARAM(1),
        );

        row_y += 38;
        let conn_w = to_wide(t("mount.dialog.connect"));
        state.connect_btn = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            PCWSTR::from_raw(conn_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(276),
            s(row_y),
            s(92),
            s(30),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_CONNECT as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();

        let cancel_w = to_wide(t("settings.btn.cancel"));
        let cancel_btn = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            PCWSTR::from_raw(cancel_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(376),
            s(row_y),
            s(92),
            s(30),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_CANCEL as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        state.cancel_btn = cancel_btn;

        {
            use crate::ui::accessibility::label_control;
            label_control(state.proto_combo, t("ftp.label.protocol"), "");
            label_control(state.name_edit, t("ftp.site_name"), "");
            label_control(state.host_edit, t("ftp.host"), "");
            label_control(state.port_edit, t("ftp.port"), "");
            label_control(state.user_edit, t("ftp.user"), "");
            label_control(state.pass_edit, t("ftp.password"), "");
            label_control(state.btn_pass_eye, t("ftp.password"), "");
            label_control(state.path_edit, t("ftp.remote_path"), "");
            label_control(state.passive_chk, t("ftp.passive"), "");
            label_control(state.untrusted_chk, t("mount.dialog.untrusted"), "");
            label_control(state.save_chk, t("mount.dialog.save_site"), "");
            label_control(state.connect_btn, t("mount.dialog.connect"), "");
            label_control(cancel_btn, t("settings.btn.cancel"), "");
        }

        update_protocol_ui(state);
        },
        |hwnd, msg, wparam, lparam, _theme| {
            if msg == WM_GETOBJECT {
                return None;
            }
            Some(unsafe { handle_mount_dlg_msg(&mut *state_ptr, hwnd, msg, wparam, lparam) })
        },
    );

    state.result.take()
}
