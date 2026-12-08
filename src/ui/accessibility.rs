//! In-process MSAA bridge for the custom-painted UI.
//!
//! Two mechanisms, both in-process (no UI Automation DLL, no external provider):
//!
//! 1. **Dynamic MSAA annotations** ([`IAccPropServices`]) for every HWND-based control. The native
//!    `COMBOBOX` / `LISTBOX` / `BUTTON` accessible object keeps its role, state and value; we
//!    override the accessible *name* (and, where useful, description/default action/value) with the
//!    text of the adjacent label. `oleacc` consults these annotations whenever a client (Narrator,
//!    NVDA, Inspect) asks ??including a screen reader started **after** the dialog was created,
//!    which the old `screen_reader_active()` native-control fallback cannot cover.
//!
//! 2. A hand-written [`IAccessible`] for windows whose content is rendered by Direct2D and has no
//!    child HWNDs (the main window). [`MainWindow`](crate::ui::main_window::MainWindow) builds a
//!    flat [`AccessibleSnapshot`] (buttons, list items, status text) and returns it from
//!    `WM_GETOBJECT` through `LresultFromObject`.
//!
//! Nothing here changes painting, layout or input; failed annotations are silent (accessibility
//! must never take the app down on an OS where `oleacc`/`IAccPropServices` is unavailable).

use std::cell::RefCell;

use windows::core::{implement, BSTR, GUID, Interface, Result, VARIANT, PCWSTR};
use windows::Win32::Foundation::{E_NOTIMPL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CoCreateInstance, IDispatch, IDispatch_Impl, CLSCTX_INPROC_SERVER, DISPPARAMS, EXCEPINFO,
    ITypeInfo,
};
use windows::Win32::UI::Accessibility::{
    CreateStdAccessibleObject, IAccPropServices, IAccessible, IAccessible_Impl, LresultFromObject,
    CLSID_AccPropServices, PROPID_ACC_DEFAULTACTION, PROPID_ACC_DESCRIPTION, PROPID_ACC_NAME,
    PROPID_ACC_ROLE, PROPID_ACC_STATE, PROPID_ACC_VALUE,
};
use windows::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};

use crate::core::path_utils::to_wide;

pub use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_CHECKBUTTON, ROLE_SYSTEM_GROUPING, ROLE_SYSTEM_LIST, ROLE_SYSTEM_LISTITEM,
    ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_STATICTEXT, ROLE_SYSTEM_TEXT, ROLE_SYSTEM_WINDOW,
};
pub use windows::Win32::UI::WindowsAndMessaging::{
    STATE_SYSTEM_CHECKED, STATE_SYSTEM_FOCUSED, STATE_SYSTEM_READONLY, STATE_SYSTEM_SELECTED,
};

/// `STATE_SYSTEM_FOCUSABLE` (not re-exported as a plain `u32` by the feature set used here).
pub const STATE_SYSTEM_FOCUSABLE: u32 = 0x0010_0000;
/// `STATE_SYSTEM_INVISIBLE`.
pub const STATE_SYSTEM_INVISIBLE: u32 = 0x0000_8000;
/// `STATE_SYSTEM_UNAVAILABLE`.
pub const STATE_SYSTEM_UNAVAILABLE: u32 = 0x0000_0001;
/// `STATE_SYSTEM_NORMAL`.
pub const STATE_SYSTEM_NORMAL: u32 = 0;

// ---------------------------------------------------------------------------------------------
// 1. Dynamic annotations (HWND controls)
// ---------------------------------------------------------------------------------------------

thread_local! {
    /// Per-thread `IAccPropServices` COM object (MSAA annotations are apartment-bound).
    static PROP_SERVICES: RefCell<Option<IAccPropServices>> = const { RefCell::new(None) };
}

/// Releases this thread's cached `IAccPropServices` object.
///
/// Call before `CoUninitialize()`: the thread-local destructor would otherwise `Release` the COM
/// object during process teardown, after the apartment is gone.
pub fn release_thread_accessibility_services() {
    PROP_SERVICES.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

/// Current thread's `IAccPropServices` COM object (created on first use).
fn prop_services() -> Option<IAccPropServices> {
    // Check cached slot first and release the RefCell borrow BEFORE calling `CoCreateInstance`,
    // which may pump STA messages and re-enter `WM_GETOBJECT` / `prop_services()`.
    let existing = PROP_SERVICES.with(|cell| cell.try_borrow().ok().and_then(|slot| slot.clone()));
    if existing.is_some() {
        return existing;
    }
    // SAFETY: COM is initialised on the UI thread by `main.rs`; a failure (for example a
    // different apartment model) just disables annotations.
    let created: Option<IAccPropServices> =
        unsafe { CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER).ok() };
    if let Some(ref services) = created {
        PROP_SERVICES.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if slot.is_none() {
                    *slot = Some(services.clone());
                }
            }
        });
    }
    created
}

fn set_hwnd_prop_str(hwnd: HWND, property: GUID, value: &str) {
    if hwnd.is_invalid() || value.is_empty() {
        return;
    }
    let Some(services) = prop_services() else {
        return;
    };
    let wide = to_wide(value);
    // SAFETY: `hwnd` is a live HWND and `wide` outlives the call; the property GUID is a constant
    // from oleacc. `OBJID_CLIENT`/`CHILDID_SELF` name the control's own accessible object.
    unsafe {
        let _ = services.SetHwndPropStr(
            hwnd,
            OBJID_CLIENT.0 as u32,
            CHILDID_SELF,
            property,
            PCWSTR::from_raw(wide.as_ptr()),
        );
    }
}

fn set_hwnd_prop_i4(hwnd: HWND, property: GUID, value: i32) {
    if hwnd.is_invalid() {
        return;
    }
    let Some(services) = prop_services() else {
        return;
    };
    let value = VARIANT::from(value);
    // SAFETY: as above; the VARIANT is a VT_I4 for the oleacc property.
    unsafe {
        let _ = services.SetHwndProp(
            hwnd,
            OBJID_CLIENT.0 as u32,
            CHILDID_SELF,
            property,
            &value,
        );
    }
}

/// Explicit accessible name for a control (what Narrator/Inspect announce first).
pub fn set_name(hwnd: HWND, name: &str) {
    set_hwnd_prop_str(hwnd, PROPID_ACC_NAME, name);
}

/// Longer description (typically the control tooltip).
pub fn set_description(hwnd: HWND, description: &str) {
    set_hwnd_prop_str(hwnd, PROPID_ACC_DESCRIPTION, description);
}

/// Current value announced for controls whose native value is missing/stale (edits, status text).
pub fn set_value(hwnd: HWND, value: &str) {
    set_hwnd_prop_str(hwnd, PROPID_ACC_VALUE, value);
}

/// Default action announced for owner-drawn buttons.
pub fn set_default_action(hwnd: HWND, action: &str) {
    set_hwnd_prop_str(hwnd, PROPID_ACC_DEFAULTACTION, action);
}

/// Overrides the MSAA role (only needed for controls whose native class role is wrong).
pub fn set_role(hwnd: HWND, role: u32) {
    set_hwnd_prop_i4(hwnd, PROPID_ACC_ROLE, role as i32);
}

/// Overrides the MSAA state word (for example a checked owner-drawn checkbox).
pub fn set_state(hwnd: HWND, state: u32) {
    set_hwnd_prop_i4(hwnd, PROPID_ACC_STATE, state as i32);
}

/// Names a control from its adjacent label and attaches the optional tooltip as its description.
///
/// This is the one call dialogs use after creating an owner-drawn field/check/combo/list.
pub fn label_control(hwnd: HWND, label: &str, description: &str) {
    set_name(hwnd, label);
    if !description.is_empty() {
        set_description(hwnd, description);
    }
}

/// Creates the standard accessible object for `hwnd` (used by the dialogs' `WM_GETOBJECT`).
///
/// # Safety
/// `hwnd` must be a live window.
pub unsafe fn standard_object(hwnd: HWND) -> Option<IAccessible> {
    if hwnd.is_invalid() {
        return None;
    }
    let mut raw: *mut core::ffi::c_void = core::ptr::null_mut();
    // SAFETY: `raw` is a valid out-parameter; the IID is a constant.
    unsafe {
        CreateStdAccessibleObject(hwnd, OBJID_CLIENT.0, &IAccessible::IID, &mut raw).ok()?;
        if raw.is_null() {
            return None;
        }
        Some(IAccessible::from_raw(raw))
    }
}

/// `LresultFromObject` wrapper for a `WM_GETOBJECT` handler.
///
/// # Safety
/// `object` must be a live COM object and `wparam` the `WM_GETOBJECT` wParam.
pub unsafe fn lresult_from_object(wparam: WPARAM, object: &IAccessible) -> LRESULT {
    // SAFETY: oleacc AddRef's the interface for the returned LRESULT.
    unsafe { LresultFromObject(&IAccessible::IID, wparam, object) }
}

// ---------------------------------------------------------------------------------------------
// 2. Custom IAccessible provider for the Direct2D-rendered main window
// ---------------------------------------------------------------------------------------------

/// One exposed element of a custom-rendered window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccessibleItem {
    /// Accessible name (label, row name, button caption).
    pub name: String,
    /// Optional description / tooltip.
    pub description: String,
    /// Current value (destination text, row status, progress).
    pub value: String,
    /// Default action name ("Press", "Open"); empty when the element has none.
    pub default_action: String,
    /// MSAA role (`ROLE_SYSTEM_*`).
    pub role: u32,
    /// MSAA state word (`STATE_SYSTEM_*`).
    pub state: u32,
    /// Screen rectangle: left, top, width, height.
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// Immutable tree snapshot taken when a client asks the main window for its object.
#[derive(Clone, Debug, Default)]
pub struct AccessibleSnapshot {
    /// Window/application name (announced for the window itself).
    pub name: String,
    /// Window description (state + status text).
    pub description: String,
    /// Flat list of exposed elements, 1-based child ids in MSAA.
    pub items: Vec<AccessibleItem>,
}

/// 1-based MSAA child id of the element at `index` (0 = self).
fn child_id(index: usize) -> i32 {
    index as i32 + 1
}

/// Resolves a `VARIANT` child id to a zero-based item index (`None` for the window itself).
fn item_index(varchild: &VARIANT) -> Option<usize> {
    if let Ok(value) = i32::try_from(varchild) {
        if value > 0 {
            return Some(value as usize - 1);
        }
    }
    None
}

fn item_name(snapshot: &AccessibleSnapshot, varchild: &VARIANT) -> String {
    match item_index(varchild).and_then(|index| snapshot.items.get(index)) {
        Some(item) => item.name.clone(),
        None => snapshot.name.clone(),
    }
}

fn item_field<F>(snapshot: &AccessibleSnapshot, varchild: &VARIANT, field: F, fallback: &str) -> String
where
    F: Fn(&AccessibleItem) -> String,
{
    match item_index(varchild).and_then(|index| snapshot.items.get(index)) {
        Some(item) => field(item),
        None => fallback.to_owned(),
    }
}

#[implement(IAccessible)]
struct WindowAccessible {
    snapshot: AccessibleSnapshot,
}

impl IDispatch_Impl for WindowAccessible_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _itinfo: u32, _lcid: u32) -> Result<ITypeInfo> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }

    fn GetIDsOfNames(
        &self,
        _riid: *const GUID,
        _rgsznames: *const PCWSTR,
        _cnames: u32,
        _lcid: u32,
        _rgdispid: *mut i32,
    ) -> Result<()> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }

    fn Invoke(
        &self,
        _dispidmember: i32,
        _riid: *const GUID,
        _lcid: u32,
        _wflags: windows::Win32::System::Com::DISPATCH_FLAGS,
        _pdispparams: *const DISPPARAMS,
        _pvarresult: *mut VARIANT,
        _pexcepinfo: *mut EXCEPINFO,
        _puargerr: *mut u32,
    ) -> Result<()> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }
}

impl IAccessible_Impl for WindowAccessible_Impl {
    fn accParent(&self) -> Result<IDispatch> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }

    fn accChildCount(&self) -> Result<i32> {
        Ok(self.snapshot.items.len() as i32)
    }

    fn get_accChild(&self, _varchild: &VARIANT) -> Result<IDispatch> {
        // Every exposed element is a simple (non-object) child.
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }

    fn get_accName(&self, varchild: &VARIANT) -> Result<BSTR> {
        let name = item_name(&self.snapshot, varchild);
        Ok(BSTR::from(name.as_str()))
    }

    fn get_accValue(&self, varchild: &VARIANT) -> Result<BSTR> {
        let value = item_field(&self.snapshot, varchild, |item| item.value.clone(), "");
        Ok(BSTR::from(value.as_str()))
    }

    fn get_accDescription(&self, varchild: &VARIANT) -> Result<BSTR> {
        let description = item_field(
            &self.snapshot,
            varchild,
            |item| item.description.clone(),
            &self.snapshot.description,
        );
        Ok(BSTR::from(description.as_str()))
    }

    fn get_accRole(&self, varchild: &VARIANT) -> Result<VARIANT> {
        let role = match item_index(varchild).and_then(|index| self.snapshot.items.get(index)) {
            Some(item) => item.role,
            None => ROLE_SYSTEM_WINDOW,
        };
        Ok(VARIANT::from(role as i32))
    }

    fn get_accState(&self, varchild: &VARIANT) -> Result<VARIANT> {
        let state = match item_index(varchild).and_then(|index| self.snapshot.items.get(index)) {
            Some(item) => item.state,
            None => 0,
        };
        Ok(VARIANT::from(state as i32))
    }

    fn get_accHelp(&self, _varchild: &VARIANT) -> Result<BSTR> {
        Ok(BSTR::new())
    }

    fn get_accHelpTopic(&self, pszhelpfile: *mut BSTR, _varchild: &VARIANT) -> Result<i32> {
        if !pszhelpfile.is_null() {
            // SAFETY: the caller passes a BSTR out-parameter for this method.
            unsafe { *pszhelpfile = BSTR::new() };
        }
        Ok(0)
    }

    fn get_accKeyboardShortcut(&self, _varchild: &VARIANT) -> Result<BSTR> {
        Ok(BSTR::new())
    }

    fn accFocus(&self) -> Result<VARIANT> {
        let focused = self
            .snapshot
            .items
            .iter()
            .position(|item| item.state & STATE_SYSTEM_FOCUSED != 0);
        Ok(VARIANT::from(
            focused.map(child_id).unwrap_or(0i32),
        ))
    }

    fn accSelection(&self) -> Result<VARIANT> {
        let selected = self
            .snapshot
            .items
            .iter()
            .position(|item| item.state & STATE_SYSTEM_SELECTED != 0);
        Ok(VARIANT::from(
            selected.map(child_id).unwrap_or(0i32),
        ))
    }

    fn get_accDefaultAction(&self, varchild: &VARIANT) -> Result<BSTR> {
        let action = item_field(&self.snapshot, varchild, |item| item.default_action.clone(), "");
        Ok(BSTR::from(action.as_str()))
    }

    fn accSelect(&self, _flagsselect: i32, _varchild: &VARIANT) -> Result<()> {
        Ok(())
    }

    fn accLocation(
        &self,
        pxleft: *mut i32,
        pytop: *mut i32,
        pcxwidth: *mut i32,
        pcyheight: *mut i32,
        varchild: &VARIANT,
    ) -> Result<()> {
        let (left, top, width, height) = match item_index(varchild)
            .and_then(|index| self.snapshot.items.get(index))
        {
            Some(item) => (item.left, item.top, item.width, item.height),
            None => (0, 0, 0, 0),
        };
        // SAFETY: all four are out-parameters supplied by the accessible client; null checks match
        // the MSAA contract (clients may omit any of them).
        unsafe {
            if !pxleft.is_null() {
                *pxleft = left;
            }
            if !pytop.is_null() {
                *pytop = top;
            }
            if !pcxwidth.is_null() {
                *pcxwidth = width;
            }
            if !pcyheight.is_null() {
                *pcyheight = height;
            }
        }
        Ok(())
    }

    fn accNavigate(&self, _navdir: i32, _varstart: &VARIANT) -> Result<VARIANT> {
        Ok(VARIANT::default())
    }

    fn accHitTest(&self, xleft: i32, ytop: i32) -> Result<VARIANT> {
        for (index, item) in self.snapshot.items.iter().enumerate() {
            if xleft >= item.left
                && xleft < item.left + item.width
                && ytop >= item.top
                && ytop < item.top + item.height
            {
                return Ok(VARIANT::from(child_id(index)));
            }
        }
        Ok(VARIANT::from(0i32))
    }

    fn accDoDefaultAction(&self, _varchild: &VARIANT) -> Result<()> {
        Ok(())
    }

    fn put_accName(&self, _varchild: &VARIANT, _szname: &BSTR) -> Result<()> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }

    fn put_accValue(&self, _varchild: &VARIANT, _szvalue: &BSTR) -> Result<()> {
        Err(windows::core::Error::from_hresult(E_NOTIMPL))
    }
}

/// Creates the custom accessible object for a snapshot; `None` when the COM object cannot be built.
pub fn window_object(snapshot: AccessibleSnapshot) -> Option<IAccessible> {
    Some(WindowAccessible { snapshot }.into())
}

/// Handles `WM_GETOBJECT` for a window that provides its own snapshot.
///
/// Returns `Some(LRESULT)` when the request was for the client object and the custom provider was
/// returned, `None` when the caller should fall back to `DefWindowProcW`.
///
/// # Safety
/// `hwnd`/`wparam`/`lparam` must be the live values of the `WM_GETOBJECT` message.
pub unsafe fn custom_wm_getobject(
    snapshot: AccessibleSnapshot,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if lparam.0 as i32 != OBJID_CLIENT.0 {
        return None;
    }
    let object = window_object(snapshot)?;
    let result = unsafe { lresult_from_object(wparam, &object) };
    if result.0 != 0 {
        Some(result)
    } else {
        None
    }
}

/// Dialog helper: returns the standard accessible object for the dialog's `WM_GETOBJECT`, so the
/// child controls (with their annotations) are enumerated through the normal oleacc path.
///
/// # Safety
/// `hwnd`/`wparam`/`lparam` must be the live values of the `WM_GETOBJECT` message.
pub unsafe fn dialog_wm_getobject(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if lparam.0 as i32 != OBJID_CLIENT.0 {
        return None;
    }
    let object = unsafe { standard_object(hwnd) }?;
    let result = unsafe { lresult_from_object(wparam, &object) };
    if result.0 != 0 {
        Some(result)
    } else {
        None
    }
}

/// Converts a client rectangle (DIP) into screen pixels for [`AccessibleItem`] locations.
pub fn screen_rect(hwnd: HWND, dip_rect: D2D_RECT_F, dpi: u32) -> (i32, i32, i32, i32) {
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let left = (dip_rect.left * scale).round() as i32;
    let top = (dip_rect.top * scale).round() as i32;
    let width = (crate::ui::theme::width(dip_rect) * scale).round().max(0.0) as i32;
    let height = (crate::ui::theme::height(dip_rect) * scale).round().max(0.0) as i32;
    let mut point = windows::Win32::Foundation::POINT { x: left, y: top };
    // SAFETY: the window is live and the point is an initialized out-parameter.
    unsafe {
        if !hwnd.is_invalid() && ClientToScreen(hwnd, &mut point).as_bool() {
            return (point.x, point.y, width, height);
        }
    }
    (left, top, width, height)
}

