//! Owner-drawn ComboBox helpers shared by the Settings, FTP and Advanced dialogs.
//!
//! A themed `CBS_DROPDOWNLIST` ignores `WM_CTLCOLOR*` and always paints its closed field with the
//! system (white) face colour, which is why dark UI screenshots show white drop-downs. The reliable
//! classic-Win32 answer is to disable visual styles for that combo (`SetWindowTheme("","" )`) and
//! owner-draw both the closed field and the list items.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, FrameRect, LineTo, MoveToEx,
    SelectObject, SetBkMode, SetTextColor, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
    HDC, HFONT, HGDIOBJ, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, RegisterClassExW,
    SendMessageW, SetLayeredWindowAttributes, ShowWindow, CB_GETLBTEXT, CB_GETLBTEXTLEN,
    CW_USEDEFAULT, LWA_ALPHA, SW_SHOWNA, WINDOW_EX_STYLE, WNDCLASSEXW, WS_DISABLED,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// `CBS_DROPDOWNLIST` / `CBS_DROPDOWN` flag that switches a combo to owner-draw.
pub const CBS_OWNERDRAWFIXED_STYLE: u32 = 0x0010;
/// `CBS_HASSTRINGS`: owner-draw combos keep their strings (needed for `CB_GETLBTEXT`).
pub const CBS_HASSTRINGS_STYLE: u32 = 0x0200;

/// `WM_MEASUREITEM` (not re-exported by the `windows` crate's messaging module list we use).
pub const WM_MEASURE_ITEM: u32 = 0x002C;

/// `ODT_COMBOBOX` control type for `DRAWITEMSTRUCT::CtlType`.
pub const ODT_COMBOBOX_TYPE: u32 = 3;
const ODS_SELECTED: u32 = 0x0001;
const ODS_DISABLED: u32 = 0x0004;
const ODS_COMBOBOXEDIT: u32 = 0x1000;

/// Colours and brushes an owner-drawn combo needs, taken from the active palette.
///
/// The brushes are owned by the dialog (one per palette slot), so painting never allocates.
#[derive(Clone, Copy, Debug)]
pub struct DarkControlColors {
    pub sunken_brush: windows::Win32::Graphics::Gdi::HBRUSH,
    pub selection_brush: windows::Win32::Graphics::Gdi::HBRUSH,
    pub text: COLORREF,
    pub text_disabled: COLORREF,
    pub selection_text: COLORREF,
}

/// Turns off visual styles for `hwnd` so `WM_CTLCOLOR*` brushes are honoured.
/// Cached `SetWindowTheme` from `uxtheme.dll`.
///
/// Every control creation used to call `LoadLibraryW("uxtheme.dll")` + `GetProcAddress` again; with
/// a few hundred controls per page switch that is measurable latency for no benefit.
type SetWindowThemeFn = unsafe extern "system" fn(HWND, PCWSTR, PCWSTR) -> i32;

fn set_window_theme_fn() -> Option<SetWindowThemeFn> {
    static CACHED: std::sync::OnceLock<Option<SetWindowThemeFn>> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let uxtheme = crate::core::path_utils::to_wide("uxtheme.dll");
        // SAFETY: uxtheme.dll is a documented system library with a stable export.
        unsafe {
            let module = windows::Win32::System::LibraryLoader::LoadLibraryW(PCWSTR::from_raw(
                uxtheme.as_ptr(),
            ))
            .ok()?;
            let proc_addr = windows::Win32::System::LibraryLoader::GetProcAddress(
                module,
                windows::core::s!("SetWindowTheme"),
            )?;
            Some(core::mem::transmute(proc_addr))
        }
    })
}

/// Applies a visual-style name to `hwnd`; `None` clears the style (classic painting).
pub fn set_window_theme(hwnd: HWND, theme_name: Option<&str>) {
    if hwnd.is_invalid() {
        return;
    }
    let Some(set_theme) = set_window_theme_fn() else {
        return;
    };
    // SAFETY: `hwnd` is live and the strings are NUL-terminated for the duration of the call.
    unsafe {
        match theme_name {
            Some(name) => {
                let wide = crate::core::path_utils::to_wide(name);
                let _ = set_theme(hwnd, PCWSTR::from_raw(wide.as_ptr()), PCWSTR::null());
            }
            None => {
                let empty = crate::core::path_utils::to_wide("");
                let _ = set_theme(
                    hwnd,
                    PCWSTR::from_raw(empty.as_ptr()),
                    PCWSTR::from_raw(empty.as_ptr()),
                );
            }
        }
    }
}

/// `SPI_GETSCREENREADER` from `winuser.h`.
const SPI_GET_SCREEN_READER: u32 = 0x0046;

/// True when a screen reader (Narrator, NVDA, JAWS, …) is running.
///
/// The app asks Windows rather than guessing: `SPI_GETSCREENREADER` is set by the OS when an
/// accessibility client is active.
pub fn screen_reader_active() -> bool {
    let mut active: i32 = 0;
    // SAFETY: the out-parameter points at a live i32; SPI_GETSCREENREADER writes a BOOL.
    let ok = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_ACTION(
                SPI_GET_SCREEN_READER,
            ),
            0,
            Some(&mut active as *mut i32 as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && active != 0
}

/// Extra ComboBox style bits for owner-drawn dark combo boxes — **empty when a screen reader runs**.
///
/// Accessibility wins over visual fidelity: an owner-drawn combo exposes no accessible name or
/// value, so when assistive technology is active the dialogs fall back to the native themed control,
/// which Windows can describe properly. Everything else (colours, spacing, layout) stays the same.
pub fn combo_owner_draw_bits() -> u32 {
    if screen_reader_active() {
        0
    } else {
        CBS_OWNERDRAWFIXED_STYLE | CBS_HASSTRINGS_STYLE
    }
}

/// True when the owner-drawn (custom painted) combo path should be used.
pub fn use_owner_drawn_combos() -> bool {
    !screen_reader_active()
}

/// Turns off visual styles for `hwnd` so `WM_CTLCOLOR*` brushes are honoured.
pub fn disable_theming(hwnd: HWND) {
    // Only meaningful for owner-drawn controls; a native themed control keeps its own painting.
    if !use_owner_drawn_combos() {
        return;
    }
    set_window_theme(hwnd, None);
}

/// Reads a combo item's string (`CB_GETLBTEXT`).
fn combo_item_text(combo: HWND, index: i32) -> String {
    // SAFETY: the combo is live; the length query and the read use the same index.
    unsafe {
        let len = SendMessageW(
            combo,
            CB_GETLBTEXTLEN,
            WPARAM(index as usize),
            windows::Win32::Foundation::LPARAM(0),
        )
        .0;
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = SendMessageW(
            combo,
            CB_GETLBTEXT,
            WPARAM(index as usize),
            windows::Win32::Foundation::LPARAM(buf.as_mut_ptr() as isize),
        )
        .0;
        if copied < 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// Paints one owner-drawn combo item. Returns `true` when the message was handled.
///
/// # Safety
/// `dis` must be the live `DRAWITEMSTRUCT` from the current `WM_DRAWITEM`.
pub unsafe fn draw_combo_item(
    dis: &DRAWITEMSTRUCT,
    colors: &DarkControlColors,
    font: HFONT,
) -> bool {
    if dis.CtlType.0 != ODT_COMBOBOX_TYPE {
        return false;
    }
    let state = dis.itemState.0;
    let disabled = (state & ODS_DISABLED) != 0;
    let selected = (state & ODS_SELECTED) != 0 && (state & ODS_COMBOBOXEDIT) == 0;

    // `itemID == -1` paints the closed field, which shows the current selection instead of an item.
    let text = if dis.itemID == u32::MAX || dis.itemID == (-1i32) as u32 {
        let sel = SendMessageW(
            dis.hwndItem,
            0x0147, // CB_GETCURSEL
            WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        )
        .0;
        if sel >= 0 {
            combo_item_text(dis.hwndItem, sel as i32)
        } else {
            String::new()
        }
    } else {
        combo_item_text(dis.hwndItem, dis.itemID as i32)
    };

    let mut rect: RECT = dis.rcItem;
    let mut text_rect: RECT = dis.rcItem;
    text_rect.left += 6;

    let background = if selected {
        colors.selection_brush
    } else {
        colors.sunken_brush
    };
    FillRect(dis.hDC, &mut rect, background);

    if font.0 != core::ptr::null_mut() {
        windows::Win32::Graphics::Gdi::SelectObject(
            HDC(dis.hDC.0),
            windows::Win32::Graphics::Gdi::HGDIOBJ(font.0),
        );
    }

    SetBkMode(dis.hDC, TRANSPARENT);
    SetTextColor(
        dis.hDC,
        if disabled {
            colors.text_disabled
        } else if selected {
            colors.selection_text
        } else {
            colors.text
        },
    );
    if !text.is_empty() {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            dis.hDC,
            &mut wide,
            &mut text_rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
    true
}

/// Recomputes the owner-draw item height for a combo box (called from `WM_MEASUREITEM`).
pub fn set_combo_item_height(combo: HWND, height_px: i32) {
    if combo.is_invalid() || height_px <= 0 {
        return;
    }
    // SAFETY: the combo is live; ITEMHEIGHT is the documented owner-draw item height message.
    unsafe {
        SendMessageW(
            combo,
            0x0153, // CB_SETITEMHEIGHT
            WPARAM((-1i32) as usize), // -1 = the closed/selection field
            windows::Win32::Foundation::LPARAM(height_px as isize),
        );
        SendMessageW(
            combo,
            0x0153,
            WPARAM(0),
            windows::Win32::Foundation::LPARAM(height_px as isize),
        );
    }
}

/// Subclasses an owner-drawn `COMBOBOX` so its closed box and dropdown chevron paint in Fluent
/// dark/light colors without a bright-white native Win32 arrow button.
pub fn subclass_dark_combo(combo: HWND, is_dark: bool) {
    if combo.is_invalid() || !use_owner_drawn_combos() {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::Shell::SetWindowSubclass(
            combo,
            Some(dark_combo_subclass_proc),
            0x5343_4342, // 'SCCB'
            usize::from(is_dark),
        );
    }
}

unsafe extern "system" fn dark_combo_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    subclass_id: usize,
    ref_data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect, LineTo,
        MoveToEx, PAINTSTRUCT, PS_SOLID, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, WM_NCDESTROY, WM_PAINT,
    };

    if msg == WM_NCDESTROY {
        let _ = windows::Win32::UI::Shell::RemoveWindowSubclass(
            hwnd,
            Some(dark_combo_subclass_proc),
            subclass_id,
        );
        return windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    if msg == WM_PAINT {
        let is_dark = ref_data != 0;
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let bg_ref = if is_dark {
            windows::Win32::Foundation::COLORREF(0x0024_2020)
        } else {
            windows::Win32::Foundation::COLORREF(0x00FF_FFFF)
        };
        let border_ref = if is_dark {
            windows::Win32::Foundation::COLORREF(0x004A_4545)
        } else {
            windows::Win32::Foundation::COLORREF(0x00C8_C8C8)
        };
        let text_ref = if is_dark {
            windows::Win32::Foundation::COLORREF(0x00FF_FFFF)
        } else {
            windows::Win32::Foundation::COLORREF(0x001B_1B1B)
        };
        let arrow_ref = if is_dark {
            windows::Win32::Foundation::COLORREF(0x00C7_C7C7)
        } else {
            windows::Win32::Foundation::COLORREF(0x0055_5555)
        };
        let sel = SendMessageW(hwnd, 0x0147, WPARAM(0), windows::Win32::Foundation::LPARAM(0)).0 as i32;
        let text = if sel >= 0 {
            combo_item_text(hwnd, sel)
        } else {
            String::new()
        };
        let combo_font = windows::Win32::Graphics::Gdi::HFONT(
            SendMessageW(hwnd, 0x0031, WPARAM(0), windows::Win32::Foundation::LPARAM(0)).0
                as *mut core::ffi::c_void,
        );
        let d2d_painted = with_d2d_dc(dc, &rc, |rt, wf| {
            let w = (rc.right - rc.left).max(1) as f32;
            let h = (rc.bottom - rc.top).max(1) as f32;
            let box_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: (w - 0.5).max(1.0),
                bottom: (h - 0.5).max(1.0),
            };
            let bg_c = d2d_color_from_colorref(bg_ref);
            rt.Clear(Some(&bg_c));
            d2d_fill_rounded_rect(rt, box_rc, 4.0, bg_ref, Some((border_ref, 1.0)));
            if !text.is_empty() {
                let text_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                    left: 8.0,
                    top: 0.0,
                    right: (w - 24.0).max(12.0),
                    bottom: h,
                };
                d2d_draw_text_with_font(
                    rt,
                    wf,
                    &text,
                    text_rc,
                    combo_font,
                    (h * 0.48).max(13.0),
                    false,
                    false,
                    text_ref,
                );
            }
            let c_arr = d2d_color_from_colorref(arrow_ref);
            if let Ok(br) = rt.CreateSolidColorBrush(&c_arr, None) {
                let cx = w - 13.0;
                let cy = h * 0.5;
                let p1 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: cx - 4.0, y: cy - 2.0 };
                let p2 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: cx, y: cy + 2.0 };
                let p3 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: cx + 4.5, y: cy - 2.5 };
                rt.DrawLine(p1, p2, &br, 1.25, None);
                rt.DrawLine(p2, p3, &br, 1.25, None);
            }
        });
        if d2d_painted {
            let _ = EndPaint(hwnd, &ps);
            return windows::Win32::Foundation::LRESULT(0);
        }

        let bg_brush = CreateSolidBrush(bg_ref);
        let border_brush = CreateSolidBrush(border_ref);
        FillRect(dc, &rc, bg_brush);
        windows::Win32::Graphics::Gdi::FrameRect(dc, &rc, border_brush);

        if !text.is_empty() {
            let font = windows::Win32::Graphics::Gdi::HFONT(
                SendMessageW(hwnd, 0x0031, WPARAM(0), windows::Win32::Foundation::LPARAM(0)).0
                    as *mut core::ffi::c_void,
            );
            if !font.is_invalid() {
                SelectObject(dc, windows::Win32::Graphics::Gdi::HGDIOBJ(font.0));
            }
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, text_ref);
            let mut text_rc = RECT {
                left: rc.left + 8,
                top: rc.top,
                right: (rc.right - 24).max(rc.left + 12),
                bottom: rc.bottom,
            };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(
                dc,
                &mut wide,
                &mut text_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }

        // Draw subtle Fluent chevron `v` on the right.
        let pen = CreatePen(PS_SOLID, 1, arrow_ref);
        let old_pen = SelectObject(dc, windows::Win32::Graphics::Gdi::HGDIOBJ(pen.0));
        let cx = rc.right - 13;
        let cy = (rc.top + rc.bottom) / 2;
        let _ = MoveToEx(dc, cx - 4, cy - 2, None);
        let _ = LineTo(dc, cx, cy + 2);
        let _ = LineTo(dc, cx + 5, cy - 3);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(pen.0));
        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(bg_brush.0));
        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(border_brush.0));
        let _ = EndPaint(hwnd, &ps);
        return windows::Win32::Foundation::LRESULT(0);
    }
    windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`) to a Direct2D `D2D1_COLOR_F`.
pub fn d2d_color_from_colorref(c: COLORREF) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    let v = c.0;
    windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
        r: (v & 0xFF) as f32 / 255.0,
        g: ((v >> 8) & 0xFF) as f32 / 255.0,
        b: ((v >> 16) & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

struct ThreadD2dState {
    factory: Option<windows::Win32::Graphics::Direct2D::ID2D1Factory>,
    write_factory: Option<windows::Win32::Graphics::DirectWrite::IDWriteFactory>,
    dc_rt: Option<windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget>,
    rt_mode: Option<crate::platform::gpu_compute::ComputeMode>,
}

impl Default for ThreadD2dState {
    fn default() -> Self {
        Self {
            factory: None,
            write_factory: None,
            dc_rt: None,
            rt_mode: None,
        }
    }
}

thread_local! {
    static D2D_UI_PAINTER: std::cell::RefCell<ThreadD2dState> =
        std::cell::RefCell::new(ThreadD2dState::default());
    static D2D_TEXT_FORMAT_CACHE: std::cell::RefCell<
        std::collections::HashMap<
            (u32, bool, bool, String),
            windows::Win32::Graphics::DirectWrite::IDWriteTextFormat,
        >,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Extracts physical pixel font height and family name from a DPI-scaled GDI `HFONT`.
///
/// # Safety
/// A non-null `hfont` must refer to a live GDI font for the duration of the call.
pub unsafe fn font_px_from_hfont(hfont: HFONT, fallback_px: f32) -> (f32, String) {
    use windows::Win32::Graphics::Gdi::{GetObjectW, HGDIOBJ, LOGFONTW};

    if !hfont.is_invalid() {
        let mut lf = LOGFONTW::default();
        let got = GetObjectW(
            HGDIOBJ(hfont.0),
            std::mem::size_of::<LOGFONTW>() as i32,
            Some(&mut lf as *mut LOGFONTW as *mut core::ffi::c_void),
        );
        if got > 0 && lf.lfHeight != 0 {
            let px_h = (lf.lfHeight.unsigned_abs() as f32).clamp(10.0, 72.0);
            let nul = lf
                .lfFaceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(lf.lfFaceName.len());
            let face = String::from_utf16_lossy(&lf.lfFaceName[..nul])
                .trim()
                .to_string();
            let family = if face.is_empty() {
                "Segoe UI".to_string()
            } else {
                face
            };
            return (px_h, family);
        }
    }
    (fallback_px.clamp(10.0, 72.0), "Segoe UI".to_string())
}

/// Runs a Direct2D + DirectWrite paint pass bound to `hdc` over `rect`.
///
/// Strictly honors `crate::platform::gpu_compute::compute_mode()`:
/// - `ComputeMode::Cpu`: uses `D2D1_RENDER_TARGET_TYPE_SOFTWARE` (zero DX11/hardware GPU).
/// - `ComputeMode::Gpu | ComputeMode::Hybrid`: uses `D2D1_RENDER_TARGET_TYPE_DEFAULT`.
///
/// Returns `true` when Direct2D succeeded; callers fall back to GDI only if `false`.
pub fn with_d2d_dc<F>(hdc: HDC, rect: &RECT, paint_fn: F) -> bool
where
    F: FnOnce(
        &windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
        &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    ),
{
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
        D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    if hdc.is_invalid() || rect.right <= rect.left || rect.bottom <= rect.top {
        return false;
    }
    let active_mode = crate::platform::gpu_compute::compute_mode();
    D2D_UI_PAINTER.with(|cell| {
        let Ok(mut st) = cell.try_borrow_mut() else {
            return false;
        };
        if st.factory.is_none() {
            st.factory = unsafe {
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()
            };
        }
        if st.write_factory.is_none() {
            st.write_factory = unsafe {
                DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok()
            };
        }
        if st.rt_mode != Some(active_mode) {
            st.dc_rt = None;
            st.rt_mode = Some(active_mode);
        }
        if st.dc_rt.is_none() {
            if let Some(factory) = st.factory.as_ref() {
                let mut props = D2D1_RENDER_TARGET_PROPERTIES::default();
                props.r#type = if active_mode == crate::platform::gpu_compute::ComputeMode::Cpu {
                    D2D1_RENDER_TARGET_TYPE_SOFTWARE
                } else {
                    D2D1_RENDER_TARGET_TYPE_DEFAULT
                };
                props.pixelFormat = D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                };
                props.dpiX = 96.0;
                props.dpiY = 96.0;
                st.dc_rt = unsafe { factory.CreateDCRenderTarget(&props).ok() };
            }
        }
        let (Some(dc_rt), Some(wf)) = (st.dc_rt.as_ref(), st.write_factory.as_ref()) else {
            return false;
        };
        unsafe {
            if dc_rt.BindDC(hdc, rect).is_err() {
                return false;
            }
            dc_rt.BeginDraw();
            dc_rt.SetTransform(&windows::Foundation::Numerics::Matrix3x2::identity());
            paint_fn(dc_rt, wf);
            match dc_rt.EndDraw(None, None) {
                Ok(()) => true,
                Err(e) => {
                    if e.code() == windows::Win32::Foundation::D2DERR_RECREATE_TARGET {
                        st.dc_rt = None;
                    }
                    false
                }
            }
        }
    })
}

/// Releases this thread's cached Direct2D / DirectWrite objects **before** the process exits.
///
/// The cache lives in `thread_local!`, so without this the Rust TLS destructor releases the
/// `ID2D1DCRenderTarget` / factory during process teardown. That release re-enters DXGI after the
/// graphics stack is already going away and raises an unhandled exception inside the TLS
/// destructor (`0xC000041D`/`0x87A` from `KERNELBASE!RaiseException`), killing the process on exit
/// as soon as any Fluent dialog painted one owner-drawn control.
///
/// The UI thread calls this from `main_window::run` after `MainWindow::shutdown`, while D2D/DXGI
/// are still fully loaded, so the TLS destructor later finds an empty cache. Safe to call more than
/// once and from any thread.
pub fn release_thread_d2d_state() {
    D2D_UI_PAINTER.with(|cell| {
        if let Ok(mut state) = cell.try_borrow_mut() {
            // Render target first (it references the factory), then the factories.
            state.dc_rt = None;
            state.write_factory = None;
            state.factory = None;
            state.rt_mode = None;
        }
    });
    D2D_TEXT_FORMAT_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.clear();
        }
    });
}

/// RAII guard that releases the thread-local Direct2D/DirectWrite cache when the GUI entry point
/// returns (or unwinds), before Rust's TLS destructors run at process exit.
///
/// Hold one for the whole lifetime of a GUI entry point (`main_window::run`, `setup::main`,
/// `keygen::main`). See [`release_thread_d2d_state`] for the fault this prevents.
pub struct ThreadD2dStateGuard;

impl Default for ThreadD2dStateGuard {
    fn default() -> Self {
        Self
    }
}

impl Drop for ThreadD2dStateGuard {
    fn drop(&mut self) {
        release_thread_d2d_state();
    }
}

/// Draws an anti-aliased Direct2D rounded rectangle with optional border into `rt`.
///
/// # Safety
/// `rt` must be a live render target on its owning thread, inside an active Direct2D draw pass.
pub unsafe fn d2d_fill_rounded_rect(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
    radius: f32,
    fill: COLORREF,
    border: Option<(COLORREF, f32)>,
) {
    let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    let c_fill = d2d_color_from_colorref(fill);
    if let Ok(br) = rt.CreateSolidColorBrush(&c_fill, None) {
        rt.FillRoundedRectangle(&rr, &br);
    }
    if let Some((bcol, sw)) = border {
        let c_b = d2d_color_from_colorref(bcol);
        if let Ok(bbr) = rt.CreateSolidColorBrush(&c_b, None) {
            rt.DrawRoundedRectangle(&rr, &bbr, sw, None);
        }
    }
}

/// Draws ClearType DirectWrite text into `rt` using a cached `IDWriteTextFormat`.
///
/// # Safety
/// `rt` must be a live render target on its owning thread, inside an active Direct2D draw pass.
pub unsafe fn d2d_draw_text_family(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    wf: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    text: &str,
    rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
    font_px: f32,
    family_name: &str,
    bold: bool,
    center: bool,
    color: COLORREF,
) {
    use windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP;
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
    };

    if text.is_empty() {
        return;
    }
    let size_px = font_px.clamp(9.0, 72.0);
    let size_key = (size_px * 10.0).round() as u32;
    let family_key = if family_name.is_empty() {
        "Segoe UI"
    } else {
        family_name
    };
    let fmt = D2D_TEXT_FORMAT_CACHE.with(|cache_cell| {
        let Ok(mut cache) = cache_cell.try_borrow_mut() else {
            return None;
        };
        let key = (size_key, bold, center, family_key.to_string());
        if let Some(existing) = cache.get(&key) {
            return Some(existing.clone());
        }
        if cache.len() >= 128 {
            cache.clear();
        }
        let mut family: Vec<u16> = family_key.encode_utf16().collect();
        family.push(0);
        let bcp = crate::ui::theme::bcp47_locale_for_language(crate::ui::i18n::current_language());
        let locale: Vec<u16> = bcp.encode_utf16().chain(std::iter::once(0)).collect();
        let weight = if bold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let created = wf
            .CreateTextFormat(
                PCWSTR::from_raw(family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                PCWSTR::from_raw(locale.as_ptr()),
            )
            .ok()?;
        let _ = created.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = created.SetTextAlignment(if center {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = created.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        cache.insert(key, created.clone());
        Some(created)
    });
    let Some(fmt) = fmt else {
        return;
    };
    let c = d2d_color_from_colorref(color);
    if let Ok(br) = rt.CreateSolidColorBrush(&c, None) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        rt.DrawText(
            &wide,
            &fmt,
            &rect,
            &br,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

/// Draws ClearType DirectWrite text into `rt` with Segoe UI.
///
/// # Safety
/// `rt` must be a live render target on its owning thread, inside an active Direct2D draw pass.
pub unsafe fn d2d_draw_text(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    wf: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    text: &str,
    rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
    font_px: f32,
    bold: bool,
    center: bool,
    color: COLORREF,
) {
    d2d_draw_text_family(
        rt,
        wf,
        text,
        rect,
        font_px,
        crate::ui::theme::resolve_installed_ui_font(),
        bold,
        center,
        color,
    );
}

/// Draws ClearType DirectWrite text matching the pixel height & family of a DPI-scaled `HFONT`.
///
/// # Safety
/// `rt` must be a live render target on its owning thread, inside an active Direct2D draw pass.
/// A non-null `hfont` must refer to a live GDI font for the duration of the call.
pub unsafe fn d2d_draw_text_with_font(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    wf: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    text: &str,
    rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
    hfont: HFONT,
    fallback_px: f32,
    bold: bool,
    center: bool,
    color: COLORREF,
) {
    let (px_h, family) = font_px_from_hfont(hfont, fallback_px);
    d2d_draw_text_family(rt, wf, text, rect, px_h, &family, bold, center, color);
}

/// Renders a Fluent dark/light owner-drawn checkbox so Win32 `BS_AUTOCHECKBOX` white boxes never appear.
///
/// # Safety
/// `hdc` must be a valid GDI device context for the duration of `WM_DRAWITEM`.
pub unsafe fn draw_fluent_checkbox(
    hdc: HDC,
    rect: &RECT,
    checked: bool,
    enabled: bool,
    is_dark: bool,
) {
    use crate::ui::theme::{self, ColorToken};
    let pal = if is_dark {
        theme::make_dark_palette()
    } else {
        theme::make_light_palette()
    };
    let to_cr = |c: theme::Color| -> COLORREF {
        COLORREF(
            ((c.rgb >> 16) & 0xFF)
                | (((c.rgb >> 8) & 0xFF) << 8)
                | ((c.rgb & 0xFF) << 16),
        )
    };
    let (fill_tok, border_tok) = if !enabled {
        (ColorToken::SurfaceSunken, ColorToken::BorderSubtle)
    } else if checked {
        (ColorToken::Accent, ColorToken::Accent)
    } else {
        (ColorToken::SurfaceSunken, ColorToken::BorderSubtle)
    };
    let w = (rect.right - rect.left).max(1) as f32;
    let h = (rect.bottom - rect.top).max(1) as f32;
    let canvas_cr = to_cr(pal.colors[ColorToken::Canvas as usize]);
    let fill_cr = to_cr(pal.colors[fill_tok as usize]);
    let border_cr = to_cr(pal.colors[border_tok as usize]);
    let check_cr = if enabled {
        to_cr(pal.colors[ColorToken::TextOnAccent as usize])
    } else {
        to_cr(pal.colors[ColorToken::TextSecondary as usize])
    };
    if with_d2d_dc(hdc, rect, |rt, _| {
        let c_bg = d2d_color_from_colorref(canvas_cr);
        rt.Clear(Some(&c_bg));
        let sz = w.min(h).clamp(12.0, 20.0);
        let top_f = (h - sz) * 0.5;
        let box_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: 0.5,
            top: top_f + 0.5,
            right: sz - 0.5,
            bottom: top_f + sz - 0.5,
        };
        d2d_fill_rounded_rect(rt, box_rc, 3.5, fill_cr, Some((border_cr, 1.0)));
        if checked {
            let c_chk = d2d_color_from_colorref(check_cr);
            if let Ok(br) = rt.CreateSolidColorBrush(&c_chk, None) {
                let p1 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: sz * 0.25,
                    y: top_f + sz * 0.52,
                };
                let p2 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: sz * 0.44,
                    y: top_f + sz * 0.72,
                };
                let p3 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: sz * 0.76,
                    y: top_f + sz * 0.30,
                };
                rt.DrawLine(p1, p2, &br, 1.8, None);
                rt.DrawLine(p2, p3, &br, 1.8, None);
            }
        }
    }) {
        return;
    }

    let canvas_brush = CreateSolidBrush(canvas_cr);
    FillRect(hdc, rect, canvas_brush);
    let _ = DeleteObject(HGDIOBJ(canvas_brush.0));

    let box_size = (rect.bottom - rect.top).min(rect.right - rect.left).clamp(12, 20);
    let top = rect.top + ((rect.bottom - rect.top - box_size) / 2);
    let box_rect = RECT {
        left: rect.left,
        top,
        right: rect.left + box_size,
        bottom: top + box_size,
    };

    let fill_brush = CreateSolidBrush(fill_cr);
    let border_brush = CreateSolidBrush(border_cr);
    FillRect(hdc, &box_rect, fill_brush);
    FrameRect(hdc, &box_rect, border_brush);
    let _ = DeleteObject(HGDIOBJ(fill_brush.0));
    let _ = DeleteObject(HGDIOBJ(border_brush.0));

    if checked {
        let pen = CreatePen(PS_SOLID, 2, check_cr);
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let w = box_rect.right - box_rect.left;
        let h = box_rect.bottom - box_rect.top;
        let _ = MoveToEx(hdc, box_rect.left + w / 4, box_rect.top + h / 2, None);
        let _ = LineTo(hdc, box_rect.left + (w * 45) / 100, box_rect.top + (h * 72) / 100);
        let _ = LineTo(hdc, box_rect.left + (w * 78) / 100, box_rect.top + (h * 28) / 100);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// RAII translucent backdrop scrim shown behind modal dialogs so popups separate cleanly from
/// underlying content.
pub struct ModalBackdrop {
    hwnd: HWND,
}

impl Drop for ModalBackdrop {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

unsafe extern "system" fn backdrop_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Creates a dark translucent scrim matching `parent`'s window rectangle. Destroyed on drop.
pub fn show_modal_backdrop(parent: HWND, is_dark: bool) -> ModalBackdrop {
    if parent.is_invalid() {
        return ModalBackdrop {
            hwnd: HWND::default(),
        };
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(parent, &mut rc) }.is_err() {
        return ModalBackdrop {
            hwnd: HWND::default(),
        };
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return ModalBackdrop {
            hwnd: HWND::default(),
        };
    }

    let class_name: Vec<u16> = "SuperCopyModalBackdropClass\0".encode_utf16().collect();
    let instance = unsafe {
        windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null()).unwrap_or_default()
    };
    static BACKDROP_CLASS_ONCE: std::sync::Once = std::sync::Once::new();
    BACKDROP_CLASS_ONCE.call_once(|| {
        let black_brush = windows::Win32::Graphics::Gdi::HBRUSH(
            unsafe {
                windows::Win32::Graphics::Gdi::GetStockObject(
                    windows::Win32::Graphics::Gdi::BLACK_BRUSH,
                )
            }
            .0,
        );
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(backdrop_wnd_proc),
            hInstance: instance.into(),
            hbrBackground: black_brush,
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });

    let ex_style = WINDOW_EX_STYLE(WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0);
    let style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(WS_POPUP.0 | WS_DISABLED.0);
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::null(),
            style,
            rc.left,
            rc.top,
            w,
            h,
            Some(&parent),
            None,
            Some(&instance.into()),
            None,
        )
    }
    .unwrap_or_default();

    if !hwnd.is_invalid() {
        let alpha = if is_dark { 145u8 } else { 95u8 };
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
    let _ = CW_USEDEFAULT;
    ModalBackdrop { hwnd }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, GetDC, ReleaseDC};

    /// Regression: the cached D2D/Write objects must be released explicitly (before process exit),
    /// not left for the thread-local destructor, which faults inside DXGI during teardown.
    #[test]
    fn release_thread_d2d_state_clears_the_cache_and_is_idempotent() {
        let screen = unsafe { GetDC(HWND::default()) };
        let mem = unsafe { CreateCompatibleDC(screen) };
        let rect = RECT {
            left: 0,
            top: 0,
            right: 32,
            bottom: 32,
        };
        let painted = with_d2d_dc(mem, &rect, |_rt, _wf| {});
        if painted {
            D2D_UI_PAINTER.with(|cell| {
                let state = cell.borrow();
                assert!(
                    state.dc_rt.is_some(),
                    "a successful DC paint must cache the render target"
                );
            });
        }
        release_thread_d2d_state();
        // Calling it again must be harmless (shutdown paths may run it twice).
        release_thread_d2d_state();
        D2D_UI_PAINTER.with(|cell| {
            let state = cell.borrow();
            assert!(state.dc_rt.is_none(), "render target must be released explicitly");
            assert!(state.factory.is_none(), "D2D factory must be released explicitly");
            assert!(
                state.write_factory.is_none(),
                "DirectWrite factory must be released explicitly"
            );
        });
        D2D_TEXT_FORMAT_CACHE.with(|cell| {
            assert!(cell.borrow().is_empty(), "text format cache must be cleared");
        });
        unsafe {
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(HWND::default(), screen);
        }
    }
}
