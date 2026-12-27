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
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    ScreenToClient, SelectObject, SetBkColor, SetBkMode, SetTextColor, DT_END_ELLIPSIS, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW, ShowWindow, BS_OWNERDRAW,
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, EN_CHANGE,
    EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, ES_PASSWORD, SW_HIDE, SW_SHOW, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDOWN, WM_PAINT, WM_SETFONT,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const ODT_LISTBOX_TYPE: u32 = 2;
const LBS_NOTIFY_FLAG: u32 = 0x0001;
const LBS_OWNERDRAWFIXED_FLAG: u32 = 0x0010;
const LBS_HASSTRINGS_FLAG: u32 = 0x0040;
const LBS_NOINTEGRALHEIGHT_FLAG: u32 = 0x0100;

/// Formats a saved/mounted site's endpoint cleanly for the Quick Mount list.
/// Fixes the legacy `:0\\` display bug for UNC shares and normalizes remote paths.
pub fn format_mount_endpoint(site: &FtpSite) -> String {
    if site.protocol.eq_ignore_ascii_case("unc") {
        let p = site.remote_path.trim();
        if !p.is_empty() {
            return p.to_string();
        }
        return site.host.trim().to_string();
    }
    let host = site.host.trim();
    let raw_path = site.remote_path.trim();
    let clean_path = if raw_path.is_empty() || raw_path == "/" {
        String::new()
    } else if raw_path.starts_with("\\\\") {
        // Legacy saved FTPS/SMB entry whose remote_path accidentally stored a UNC path
        format!(" · {raw_path}")
    } else if raw_path.starts_with('/') {
        raw_path.to_string()
    } else {
        format!("/{raw_path}")
    };
    if site.port > 0 {
        format!("{host}:{}{clean_path}", site.port)
    } else {
        format!("{host}{clean_path}")
    }
}

fn protocol_badge_label(proto: &str) -> String {
    match proto.to_ascii_lowercase().as_str() {
        "ftps" | "ftps_explicit" => "FTPS".to_string(),
        "ftps_implicit" => "FTPS-I".to_string(),
        "sftp" => "SFTP".to_string(),
        "webdav" | "webdavs" => "WebDAV".to_string(),
        "nfs" => "NFS".to_string(),
        "unc" | "smb" => "UNC".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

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
    card_brush: HBRUSH,
    edit_brush: HBRUSH,
    accent_brush: HBRUSH,
    canvas_color: COLORREF,
    card_color: COLORREF,
    edit_color: COLORREF,
    text_color: COLORREF,
    muted_color: COLORREF,
    selection_text_color: COLORREF,
    font: HFONT,
    bold_font: HFONT,
    title_font: HFONT,
    small_font: HFONT,
    form_card_top_dip: i32,
    form_card_bottom_dip: i32,
    footer_top_dip: i32,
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

unsafe fn update_protocol_ui(state: &mut MountDialogState, hwnd: HWND) {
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

    // Dynamic vertical reflow inside the Fluent form card (zero empty gap in UNC mode).
    state.form_card_top_dip = 166;
    let mut row_y = 250;
    if vis.show_host_port {
        move_ctl(state.lbl_host, 30, row_y + 4, 92, 20);
        move_ctl(state.host_edit, 130, row_y + 4, 152, 20);
        move_ctl(state.discover_btn, 294, row_y, 52, 28);
        move_ctl(state.lbl_port, 354, row_y + 4, 52, 20);
        move_ctl(state.port_edit, 412, row_y + 4, 70, 20);
        row_y += 38;
    }
    if vis.show_credentials {
        move_ctl(state.lbl_user, 30, row_y + 4, 92, 20);
        move_ctl(state.user_edit, 130, row_y + 4, 352, 20);
        row_y += 38;
        move_ctl(state.lbl_pass, 30, row_y + 4, 92, 20);
        move_ctl(state.pass_edit, 130, row_y + 4, 314, 20);
        move_ctl(state.btn_pass_eye, 454, row_y, 32, 28);
        row_y += 38;
    }
    move_ctl(state.lbl_path, 30, row_y + 4, 92, 20);
    move_ctl(state.path_edit, 130, row_y + 4, 352, 20);
    row_y += 40;

    if vis.show_passive {
        move_ctl(state.passive_chk, 126, row_y + 2, 18, 18);
        move_ctl(state.lbl_passive, 150, row_y + 2, 166, 20);
        move_ctl(state.save_chk, 322, row_y + 2, 18, 18);
        move_ctl(state.lbl_save, 346, row_y + 2, 146, 20);
    } else {
        move_ctl(state.save_chk, 126, row_y + 2, 18, 18);
        move_ctl(state.lbl_save, 150, row_y + 2, 220, 20);
    }
    row_y += 28;
    if vis.show_untrusted_cert {
        move_ctl(state.untrusted_chk, 126, row_y + 2, 18, 18);
        move_ctl(state.lbl_untrusted, 150, row_y + 2, 340, 20);
        row_y += 28;
    }
    state.form_card_bottom_dip = row_y + 10;
    let status_y = state.form_card_bottom_dip + 10;
    move_ctl(state.status_lbl, 20, status_y, 480, 24);
    state.footer_top_dip = status_y + 30;
    let btn_y = state.footer_top_dip + 12;
    move_ctl(state.connect_btn, 306, btn_y, 96, 32);
    move_ctl(state.cancel_btn, 410, btn_y, 92, 32);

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
    let _ = InvalidateRect(hwnd, None, true);
}

unsafe fn handle_mount_dlg_msg(
    state: &mut MountDialogState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONDOWN => {
            // Invariant #14: blur focused EDIT/COMBOBOX on outside click.
            let _ = SetFocus(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let s = |v: i32| -> f32 { (v as f32) * (state.dpi as f32) / 96.0 };
            let pal = if state.dark {
                theme::make_dark_palette()
            } else {
                theme::make_light_palette()
            };
            let focused = GetFocus();
            let edits = [
                state.name_edit,
                state.host_edit,
                state.port_edit,
                state.user_edit,
                state.pass_edit,
                state.path_edit,
            ];
            let mut edit_boxes: Vec<(D2D_RECT_F, bool)> = Vec::new();
            for ed in edits {
                if !ed.is_invalid()
                    && windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(ed).as_bool()
                {
                    let mut rc = RECT::default();
                    if GetWindowRect(ed, &mut rc).is_ok() {
                        let mut tl = windows::Win32::Foundation::POINT {
                            x: rc.left,
                            y: rc.top,
                        };
                        let mut br = windows::Win32::Foundation::POINT {
                            x: rc.right,
                            y: rc.bottom,
                        };
                        let _ = ScreenToClient(hwnd, &mut tl);
                        let _ = ScreenToClient(hwnd, &mut br);
                        let pad_x = s(5);
                        let pad_y = s(4);
                        edit_boxes.push((
                            D2D_RECT_F {
                                left: tl.x as f32 - pad_x,
                                top: tl.y as f32 - pad_y,
                                right: br.x as f32 + pad_x,
                                bottom: br.y as f32 + pad_y,
                            },
                            focused == ed,
                        ));
                    }
                }
            }

            let painted = dark_controls::with_d2d_dc(hdc, &client, |rt, _dw| {
                let canvas_c = theme::to_d2d1(pal.colors[ColorToken::Canvas as usize]);
                let card_c = theme::to_d2d1(pal.colors[ColorToken::Surface as usize]);
                let sunken_c = theme::to_d2d1(pal.colors[ColorToken::SurfaceSunken as usize]);
                let stroke_c = theme::to_d2d1(pal.colors[ColorToken::BorderSubtle as usize]);
                let accent_c = theme::to_d2d1(pal.colors[ColorToken::Accent as usize]);
                let divider_c = D2D1_COLOR_F {
                    a: 0.35,
                    ..stroke_c
                };

                rt.Clear(Some(&canvas_c));

                let Ok(card_br) = rt.CreateSolidColorBrush(&card_c, None) else {
                    return;
                };
                let Ok(sunken_br) = rt.CreateSolidColorBrush(&sunken_c, None) else {
                    return;
                };
                let Ok(stroke_br) = rt.CreateSolidColorBrush(&stroke_c, None) else {
                    return;
                };
                let Ok(accent_br) = rt.CreateSolidColorBrush(&accent_c, None) else {
                    return;
                };
                let Ok(div_br) = rt.CreateSolidColorBrush(&divider_c, None) else {
                    return;
                };

                let radius = s(8);
                // Card 1: Saved & Active Mounts
                let list_card = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: s(18),
                        top: s(54),
                        right: (client.right as f32) - s(18),
                        bottom: s(156),
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.FillRoundedRectangle(&list_card, &card_br);
                rt.DrawRoundedRectangle(&list_card, &stroke_br, 1.0, None);

                // Card 2: Connection Form
                let form_card = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: s(18),
                        top: s(state.form_card_top_dip),
                        right: (client.right as f32) - s(18),
                        bottom: s(state.form_card_bottom_dip),
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.FillRoundedRectangle(&form_card, &card_br);
                rt.DrawRoundedRectangle(&form_card, &stroke_br, 1.0, None);

                // Fluent rounded input frames + accent focus underline for each visible EDIT
                let in_r = s(5);
                for (er, is_focused) in &edit_boxes {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: *er,
                        radiusX: in_r,
                        radiusY: in_r,
                    };
                    rt.FillRoundedRectangle(&rr, &sunken_br);
                    rt.DrawRoundedRectangle(
                        &rr,
                        if *is_focused { &accent_br } else { &stroke_br },
                        if *is_focused { 1.5 } else { 1.0 },
                        None,
                    );
                    if *is_focused {
                        rt.DrawLine(
                            D2D_POINT_2F {
                                x: er.left + in_r,
                                y: er.bottom - 0.75,
                            },
                            D2D_POINT_2F {
                                x: er.right - in_r,
                                y: er.bottom - 0.75,
                            },
                            &accent_br,
                            2.0,
                            None,
                        );
                    }
                }

                // Footer separator line
                let fy = s(state.footer_top_dip);
                rt.DrawLine(
                    D2D_POINT_2F { x: 0.0, y: fy },
                    D2D_POINT_2F {
                        x: client.right as f32,
                        y: fy,
                    },
                    &div_br,
                    1.0,
                    None,
                );
            });
            if !painted && !state.canvas_brush.is_invalid() {
                FillRect(hdc, &client, state.canvas_brush);
            }
            // Header title + subtitle painted directly on canvas
            SetBkMode(hdc, TRANSPARENT);
            let old_f = SelectObject(hdc, HGDIOBJ(state.title_font.0));
            SetTextColor(hdc, state.text_color);
            let mut title_rc = RECT {
                left: s(20) as i32,
                top: s(10) as i32,
                right: client.right - s(20) as i32,
                bottom: s(32) as i32,
            };
            let mut title_w: Vec<u16> = t("mount.dialog.title").encode_utf16().collect();
            let _ = DrawTextW(
                hdc,
                &mut title_w,
                &mut title_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            SelectObject(hdc, HGDIOBJ(state.small_font.0));
            SetTextColor(hdc, state.muted_color);
            let mut sub_rc = RECT {
                left: s(20) as i32,
                top: s(32) as i32,
                right: client.right - s(20) as i32,
                bottom: s(48) as i32,
            };
            let mut sub_w: Vec<u16> = crate::ui::i18n::tf("mount.dialog.subtitle")
                .encode_utf16()
                .collect();
            let _ = DrawTextW(
                hdc,
                &mut sub_w,
                &mut sub_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            SelectObject(hdc, old_f);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MEASURE_ITEM => {
            let measure = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
            if measure.CtlType.0 == ODT_COMBOBOX_TYPE {
                measure.itemHeight = ((24 * state.dpi.max(96) as i32) / 96) as u32;
                return LRESULT(1);
            }
            if measure.CtlType.0 == ODT_LISTBOX_TYPE {
                measure.itemHeight = ((30 * state.dpi.max(96) as i32) / 96) as u32;
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if dis.CtlType.0 == ODT_LISTBOX_TYPE && dis.CtlID == 230 {
                let s = |v: i32| -> i32 { (v * state.dpi as i32) / 96 };
                let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
                let pal = if state.dark {
                    theme::make_dark_palette()
                } else {
                    theme::make_light_palette()
                };
                let _ = dark_controls::with_d2d_dc(dis.hDC, &dis.rcItem, |rt, _dw| {
                    let bg = theme::to_d2d1(pal.colors[ColorToken::Surface as usize]);
                    rt.Clear(Some(&bg));
                    if selected {
                        let sel_c = D2D1_COLOR_F {
                            a: if state.dark { 0.24 } else { 0.16 },
                            ..theme::to_d2d1(pal.colors[ColorToken::Accent as usize])
                        };
                        if let Ok(br) = rt.CreateSolidColorBrush(&sel_c, None) {
                            let rr = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: (dis.rcItem.left + s(2)) as f32,
                                    top: (dis.rcItem.top + s(2)) as f32,
                                    right: (dis.rcItem.right - s(2)) as f32,
                                    bottom: (dis.rcItem.bottom - s(2)) as f32,
                                },
                                radiusX: s(5) as f32,
                                radiusY: s(5) as f32,
                            };
                            rt.FillRoundedRectangle(&rr, &br);
                        }
                    }
                    if let Some(site) = state.saved_sites.get(dis.itemID as usize) {
                        let pill_c = if site.protocol.eq_ignore_ascii_case("unc") {
                            D2D1_COLOR_F { r: 0.18, g: 0.56, b: 0.42, a: 0.25 }
                        } else {
                            D2D1_COLOR_F {
                                a: 0.22,
                                ..theme::to_d2d1(pal.colors[ColorToken::Accent as usize])
                            }
                        };
                        if let Ok(pbr) = rt.CreateSolidColorBrush(&pill_c, None) {
                            let pill = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: (dis.rcItem.left + s(6)) as f32,
                                    top: (dis.rcItem.top + s(5)) as f32,
                                    right: (dis.rcItem.left + s(60)) as f32,
                                    bottom: (dis.rcItem.bottom - s(5)) as f32,
                                },
                                radiusX: s(4) as f32,
                                radiusY: s(4) as f32,
                            };
                            rt.FillRoundedRectangle(&pill, &pbr);
                        }
                    }
                });
                SetBkMode(dis.hDC, TRANSPARENT);
                let old_f = SelectObject(dis.hDC, HGDIOBJ(state.font.0));
                if let Some(site) = state.saved_sites.get(dis.itemID as usize) {
                    SelectObject(dis.hDC, HGDIOBJ(state.bold_font.0));
                    SetTextColor(
                        dis.hDC,
                        to_color_ref(pal.colors[ColorToken::Accent as usize]),
                    );
                    let badge = protocol_badge_label(&site.protocol);
                    let mut badge_w: Vec<u16> = badge.encode_utf16().collect();
                    let mut badge_rc = RECT {
                        left: dis.rcItem.left + s(10),
                        top: dis.rcItem.top,
                        right: dis.rcItem.left + s(58),
                        bottom: dis.rcItem.bottom,
                    };
                    let _ = DrawTextW(
                        dis.hDC,
                        &mut badge_w,
                        &mut badge_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                    );

                    SetTextColor(dis.hDC, state.text_color);
                    let mut name_w: Vec<u16> = site.name.encode_utf16().collect();
                    let mut name_rc = RECT {
                        left: dis.rcItem.left + s(68),
                        top: dis.rcItem.top,
                        right: dis.rcItem.left + s(178),
                        bottom: dis.rcItem.bottom,
                    };
                    let _ = DrawTextW(
                        dis.hDC,
                        &mut name_w,
                        &mut name_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );

                    SelectObject(dis.hDC, HGDIOBJ(state.small_font.0));
                    SetTextColor(dis.hDC, state.muted_color);
                    let ep = format_mount_endpoint(site);
                    let mut ep_w: Vec<u16> = ep.encode_utf16().collect();
                    let mut ep_rc = RECT {
                        left: dis.rcItem.left + s(184),
                        top: dis.rcItem.top,
                        right: dis.rcItem.right - s(8),
                        bottom: dis.rcItem.bottom,
                    };
                    let _ = DrawTextW(
                        dis.hDC,
                        &mut ep_w,
                        &mut ep_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                } else {
                    SetTextColor(dis.hDC, state.muted_color);
                    let mut empty_w: Vec<u16> = crate::ui::i18n::tf("mount.saved_list_empty")
                        .encode_utf16()
                        .collect();
                    let mut rc = RECT {
                        left: dis.rcItem.left + s(8),
                        top: dis.rcItem.top,
                        right: dis.rcItem.right - s(8),
                        bottom: dis.rcItem.bottom,
                    };
                    let _ = DrawTextW(
                        dis.hDC,
                        &mut empty_w,
                        &mut rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }
                SelectObject(dis.hDC, old_f);
                return LRESULT(1);
            }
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
                let is_status = ctrl == state.status_lbl;
                SetTextColor(hdc, if is_status { state.muted_color } else { state.text_color });
                return LRESULT(
                    if is_status {
                        state.canvas_brush.0
                    } else {
                        state.card_brush.0
                    } as isize,
                );
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            if !state.card_brush.is_invalid() {
                return LRESULT(state.card_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            if !state.edit_brush.is_invalid() {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetBkColor(hdc, state.edit_color);
                SetTextColor(hdc, state.text_color);
                return LRESULT(state.edit_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORLISTBOX => {
            if !state.card_brush.is_invalid() {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetBkColor(hdc, state.card_color);
                SetTextColor(hdc, state.text_color);
                return LRESULT(state.card_brush.0 as isize);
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
            if notif == EN_SETFOCUS || notif == EN_KILLFOCUS {
                let _ = InvalidateRect(hwnd, None, false);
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
                update_protocol_ui(state, hwnd);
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
                        update_protocol_ui(state, hwnd);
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

                let corr = crate::core::remote::mount_path::autocorrect_mount_input(
                    proto,
                    &path,
                    &host,
                );
                let path = if corr.corrected_path.is_empty() {
                    path
                } else {
                    corr.corrected_path
                };
                let host = if host.is_empty() {
                    corr.detected_host.unwrap_or_default()
                } else {
                    host
                };
                let user = if user.is_empty() {
                    corr.detected_user.unwrap_or_default()
                } else {
                    user
                };
                let port = corr.detected_port.unwrap_or(port);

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

                let keep_creds = vis.show_credentials || (proto == "unc" && !user.is_empty());
                let encrypted_password = if pass.is_empty() || !keep_creds {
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
                    user: if keep_creds {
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
            if !state.card_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.card_brush.0));
                state.card_brush = HBRUSH::default();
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
            if !state.title_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.title_font.0));
                state.title_font = HFONT::default();
            }
            if !state.small_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(state.small_font.0));
                state.small_font = HFONT::default();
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

    let title_font = unsafe {
        CreateFontW(
            -s(17),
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
    let small_font = unsafe {
        CreateFontW(
            -s(12),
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

    let mut state = Box::new(MountDialogState {
        dark: is_dark,
        dpi: eff_dpi,
        canvas_brush: HBRUSH::default(),
        card_brush: HBRUSH::default(),
        edit_brush: HBRUSH::default(),
        accent_brush: HBRUSH::default(),
        canvas_color: COLORREF(0),
        card_color: COLORREF(0),
        edit_color: COLORREF(0),
        text_color: COLORREF(0),
        muted_color: COLORREF(0),
        selection_text_color: COLORREF(0),
        font,
        bold_font,
        title_font,
        small_font,
        form_card_top_dip: 166,
        form_card_bottom_dip: 472,
        footer_top_dip: 510,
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
        520,
        566,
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
            state.card_color = to_color_ref(pal.colors[ColorToken::Surface as usize]);
            state.edit_color = to_color_ref(pal.colors[ColorToken::SurfaceSunken as usize]);
            state.text_color = to_color_ref(pal.colors[ColorToken::TextPrimary as usize]);
            state.muted_color = to_color_ref(pal.colors[ColorToken::TextSecondary as usize]);
            state.selection_text_color = to_color_ref(pal.colors[ColorToken::TextOnAccent as usize]);
            state.canvas_brush = CreateSolidBrush(state.canvas_color);
            state.card_brush = CreateSolidBrush(state.card_color);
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
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        ES_AUTOHSCROLL as u32 | extra_style,
                    ),
                s(ex),
                s(ey + 4),
                s(ew),
                s(20),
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

        // Auto-shown current mounts & saved sites card at the top
        mk_lbl(crate::ui::i18n::tf("mount.saved_list_label"), 30, 58, 456, 0, 0);
        state.saved_list = CreateWindowExW(
            Default::default(),
            w!("LISTBOX"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LBS_NOTIFY_FLAG
                        | LBS_OWNERDRAWFIXED_FLAG
                        | LBS_HASSTRINGS_FLAG
                        | LBS_NOINTEGRALHEIGHT_FLAG,
                ),
            s(26),
            s(82),
            s(468),
            s(68),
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
                    "[{}] {} — {}",
                    protocol_badge_label(&site.protocol),
                    site.name,
                    format_mount_endpoint(site)
                );
                let row_w = to_wide(&row);
                SendMessageW(state.saved_list, 0x0180, WPARAM(0), LPARAM(row_w.as_ptr() as isize));
            }
        }

        let mut row_y = 176;
        mk_lbl(t("ftp.label.protocol"), 30, row_y, 92, 0, 0);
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
            s(126),
            s(row_y),
            s(360),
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
        dark_controls::set_combo_item_height(state.proto_combo, s(24));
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

        row_y += 38;
        mk_lbl(t("ftp.site_name"), 30, row_y, 92, 0, 0);
        state.name_edit = mk_edit(ID_NAME, 130, row_y, 352, 0);

        row_y += 38;
        state.lbl_host = mk_lbl(t("ftp.host"), 30, row_y, 92, 0, 0);
        state.host_edit = mk_edit(ID_HOST, 130, row_y, 152, 0);
        let smb_w = to_wide(t("mount.discover"));
        state.discover_btn = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            PCWSTR::from_raw(smb_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(294),
            s(row_y),
            s(52),
            s(28),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_DISCOVER_SMB as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        state.lbl_port = mk_lbl(t("ftp.port"), 354, row_y, 52, 0, 0);
        state.port_edit = mk_edit(ID_PORT, 412, row_y, 70, 0);
        set_port_auto(state, "21");

        row_y += 38;
        state.lbl_user = mk_lbl(t("ftp.user"), 30, row_y, 92, 0, 0);
        state.user_edit = mk_edit(ID_USER, 130, row_y, 352, 0);

        row_y += 38;
        state.lbl_pass = mk_lbl(t("ftp.password"), 30, row_y, 92, 0, 0);
        state.pass_edit = mk_edit(ID_PASS, 130, row_y, 314, ES_PASSWORD as u32);
        state.btn_pass_eye = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(454),
            s(row_y),
            s(32),
            s(28),
            Some(&hwnd),
            Some(&windows::Win32::UI::WindowsAndMessaging::HMENU(
                ID_PASS_EYE as isize as *mut c_void,
            )),
            Some(&instance),
            None,
        )
        .unwrap_or_default();

        row_y += 38;
        state.lbl_path = mk_lbl(t("ftp.remote_path"), 30, row_y, 92, 0, 0);
        state.path_edit = mk_edit(ID_PATH, 130, row_y, 352, 0);
        set_text(state.path_edit, "/");

        row_y += 40;
        let (p_chk, p_lbl) = mk_chk(ID_PASSIVE, ID_LBL_PASSIVE, t("ftp.passive"), 126, row_y, 166);
        state.passive_chk = p_chk;
        state.lbl_passive = p_lbl;
        let (s_chk, s_lbl) = mk_chk(
            ID_SAVE_SITE,
            ID_LBL_SAVE_SITE,
            t("mount.dialog.save_site"),
            322,
            row_y,
            146,
        );
        state.save_chk = s_chk;
        state.lbl_save = s_lbl;

        row_y += 28;
        let (u_chk, u_lbl) = mk_chk(
            ID_UNTRUSTED,
            ID_LBL_UNTRUSTED,
            t("mount.dialog.untrusted"),
            126,
            row_y,
            340,
        );
        state.untrusted_chk = u_chk;
        state.lbl_untrusted = u_lbl;

        row_y += 38;
        state.status_lbl = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE,
            s(20),
            s(row_y),
            s(480),
            s(24),
            Some(&hwnd),
            None,
            Some(&instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(
            state.status_lbl,
            WM_SETFONT,
            WPARAM(small_font.0 as usize),
            LPARAM(1),
        );

        row_y += 42;
        let conn_w = to_wide(t("mount.dialog.connect"));
        state.connect_btn = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            PCWSTR::from_raw(conn_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_OWNERDRAW as u32),
            s(306),
            s(row_y),
            s(96),
            s(32),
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
            s(410),
            s(row_y),
            s(92),
            s(32),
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

        update_protocol_ui(state, hwnd);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_endpoint_formatter_removes_unc_zero_port_bug() {
        let unc = FtpSite {
            name: "100.73.53.46".to_string(),
            protocol: "unc".to_string(),
            host: String::new(),
            port: 0,
            remote_path: r"\\100.73.53.46\photo".to_string(),
            ..FtpSite::default()
        };
        assert_eq!(format_mount_endpoint(&unc), r"\\100.73.53.46\photo");

        let ftps = FtpSite {
            name: "mango".to_string(),
            protocol: "ftps_explicit".to_string(),
            host: "100.73.53.46".to_string(),
            port: 21,
            remote_path: "/home".to_string(),
            ..FtpSite::default()
        };
        assert_eq!(format_mount_endpoint(&ftps), "100.73.53.46:21/home");
        assert_eq!(protocol_badge_label(&ftps.protocol), "FTPS");
        assert_eq!(protocol_badge_label(&unc.protocol), "UNC");
    }
}
