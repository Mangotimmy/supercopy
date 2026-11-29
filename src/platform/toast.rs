//! Windows Action Center integration for transfer-complete notifications.
//!
//! Unpackaged Win32 apps need an AppUserModelID and a Start-menu shortcut for a persistent toast.
//! We set the process AUMID and attempt the WinRT toast path; callers fall back to the tray balloon
//! when `Show` fails (for example on systems where the shortcut has not been created yet).

use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use windows::core::{Interface, PROPVARIANT, HSTRING, PCWSTR};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification, ToastNotificationManager,
    ToastTemplateType,
};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};

/// Stable AUMID for SuperCopy's unattended/desktop notifications.
pub const APP_USER_MODEL_ID: &str = "SuperCopy.Desktop";

/// Posted to the main window when the user clicks a SuperCopy toast.
pub const TOAST_ACTIVATED_MESSAGE: u32 = 0x8000 + 36;

/// Upper bound on retained live toasts so unattended runs never leak memory even if
/// Windows suppresses a Dismissed/Failed callback.
const MAX_ACTIVE_TOASTS: usize = 16;

static TOAST_TARGET: AtomicIsize = AtomicIsize::new(0);
static NEXT_TOAST_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_TOASTS: OnceLock<Mutex<ActiveToastRegistry<ToastNotification>>> = OnceLock::new();

/// Bounded registry that retains active `ToastNotification` WinRT objects until
/// Windows invokes `Activated`, `Dismissed`, or `Failed` (or the cap evicts the oldest).
struct ActiveToastRegistry<T> {
    items: Vec<(u64, T)>,
    max_len: usize,
}

impl<T> ActiveToastRegistry<T> {
    fn new(max_len: usize) -> Self {
        Self {
            items: Vec::new(),
            max_len: max_len.max(1),
        }
    }

    fn insert(&mut self, id: u64, value: T) {
        if self.items.len() >= self.max_len {
            let overflow = self.items.len() + 1 - self.max_len;
            self.items.drain(0..overflow);
        }
        self.items.push((id, value));
    }

    fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.items.iter().position(|(entry_id, _)| *entry_id == id) {
            self.items.remove(pos);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.items.len()
    }
}

fn active_toasts() -> &'static Mutex<ActiveToastRegistry<ToastNotification>> {
    ACTIVE_TOASTS.get_or_init(|| Mutex::new(ActiveToastRegistry::new(MAX_ACTIVE_TOASTS)))
}

fn retain_toast(id: u64, toast: ToastNotification) {
    if let Ok(mut guard) = active_toasts().lock() {
        guard.insert(id, toast);
    }
}

fn release_toast(id: u64) {
    if let Ok(mut guard) = active_toasts().lock() {
        guard.remove(id);
    }
}

/// Sets the window that should be restored/focused when a toast is clicked.
pub fn set_target_hwnd(hwnd: isize) {
    TOAST_TARGET.store(hwnd, Ordering::Relaxed);
}

/// Sets the process-wide AUMID and registers its display name + icon in HKCU so Windows Action
/// Center always displays "SuperCopy" and the real app icon instead of a raw AUMID or exe name.
pub fn set_app_user_model_id() {
    register_aumid_in_registry();
    let wide: Vec<u16> = APP_USER_MODEL_ID
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
            windows::core::PCWSTR::from_raw(wide.as_ptr()),
        );
    }
}

/// Registers `HKCU\Software\Classes\AppUserModelId\SuperCopy.Desktop` with DisplayName = "SuperCopy"
/// and IconUri pointing to the current executable's embedded icon resource.
fn register_aumid_in_registry() {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let subkey: Vec<u16> = format!("Software\\Classes\\AppUserModelId\\{}", APP_USER_MODEL_ID)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(subkey.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_ok()
        {
            let set_sz = |name: &str, val: &str| {
                let nw: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let vw: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(vw.as_ptr() as *const u8, vw.len() * 2);
                let _ = RegSetValueExW(hkey, PCWSTR::from_raw(nw.as_ptr()), 0, REG_SZ, Some(bytes));
            };
            set_sz("DisplayName", "SuperCopy");
            set_sz("IconBackgroundColor", "FF0F6CBD");
            if let Ok(exe) = std::env::current_exe() {
                set_sz("IconUri", &format!("{},0", exe.to_string_lossy()));
            }
            let _ = RegCloseKey(hkey);
        }
    }
}

/// Shows a two-line toast. Returns false when WinRT is unavailable or the AUMID is not registered.
pub fn show_toast(title: &str, body: &str) -> bool {
    ensure_start_menu_shortcut();
    // The main window thread initializes COM apartment-threaded at startup; WinRT shares it.
    match show_toast_inner(title, body) {
        Ok(()) => true,
        Err(err) => {
            crate::platform::console::log_event(
                "TOAST",
                &format!("Windows toast unavailable, using tray fallback: {err}"),
            );
            false
        }
    }
}

fn show_toast_inner(title: &str, body: &str) -> windows::core::Result<()> {
    let xml: XmlDocument =
        ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
    let nodes = xml.GetElementsByTagName(&HSTRING::from("text"))?;
    if let Ok(node) = nodes.Item(0) {
        let text = xml.CreateTextNode(&HSTRING::from(title))?;
        node.AppendChild(&text)?;
    }
    if let Ok(node) = nodes.Item(1) {
        let text = xml.CreateTextNode(&HSTRING::from(body))?;
        node.AppendChild(&text)?;
    }
    // Enforce silent toast (no-sound invariant).
    if let Ok(root) = xml.DocumentElement() {
        if let Ok(audio) = xml.CreateElement(&HSTRING::from("audio")) {
            let _ = audio.SetAttribute(&HSTRING::from("silent"), &HSTRING::from("true"));
            let _ = root.AppendChild(&audio);
        }
    }
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    let target = TOAST_TARGET.load(Ordering::Relaxed);
    if target != 0 {
        let toast_id = NEXT_TOAST_ID.fetch_add(1, Ordering::Relaxed);
        let activated = TypedEventHandler::<ToastNotification, windows::core::IInspectable>::new(
            move |_, _| {
                let hwnd = HWND(target as *mut core::ffi::c_void);
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        hwnd,
                        TOAST_ACTIVATED_MESSAGE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                release_toast(toast_id);
                Ok(())
            },
        );
        let dismissed =
            TypedEventHandler::<ToastNotification, ToastDismissedEventArgs>::new(move |_, _| {
                release_toast(toast_id);
                Ok(())
            });
        let failed =
            TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, _| {
                release_toast(toast_id);
                Ok(())
            });
        toast.Activated(&activated)?;
        let _ = toast.Dismissed(&dismissed);
        let _ = toast.Failed(&failed);
        let notifier =
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_USER_MODEL_ID))?;
        retain_toast(toast_id, toast.clone());
        if let Err(err) = notifier.Show(&toast) {
            release_toast(toast_id);
            return Err(err);
        }
        return Ok(());
    }
    let notifier =
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_USER_MODEL_ID))?;
    notifier.Show(&toast)?;
    Ok(())
}

/// Creates a Start-menu shortcut carrying the AUMID; unpackaged Win32 toasts require it.
fn ensure_start_menu_shortcut() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if let Err(err) = create_start_menu_shortcut() {
            crate::platform::console::log_event(
                "TOAST",
                &format!("Could not register the Start-menu AUMID shortcut: {err}"),
            );
        }
    });
}

fn create_start_menu_shortcut() -> windows::core::Result<()> {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        return Ok(());
    }
    let programs = std::path::PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs");
    let shortcut = programs.join("SuperCopy.lnk");
    if shortcut.exists() {
        return Ok(());
    }
    if let Err(_err) = std::fs::create_dir_all(&programs) {
        return Err(windows::core::Error::from_win32());
    }
    let exe = std::env::current_exe().map_err(|_| windows::core::Error::from_win32())?;
    let exe_wide = wide(&exe.to_string_lossy());
    let shortcut_wide = wide(&shortcut.to_string_lossy());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR::from_raw(exe_wide.as_ptr()))?;
        link.SetIconLocation(PCWSTR::from_raw(exe_wide.as_ptr()), 0)?;
        let store: IPropertyStore = link.cast()?;
        let key = PROPERTYKEY {
            fmtid: windows::core::GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
            pid: 5,
        };
        let value = PROPVARIANT::from(APP_USER_MODEL_ID);
        store.SetValue(&key, &value)?;
        store.Commit()?;
        let file: IPersistFile = link.cast()?;
        file.Save(PCWSTR::from_raw(shortcut_wide.as_ptr()), BOOL(1))?;
    }
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_toast_registry_removes_and_bounds_entries() {
        let mut reg = ActiveToastRegistry::new(3);
        reg.insert(1, "a");
        reg.insert(2, "b");
        reg.insert(3, "c");
        assert_eq!(reg.len(), 3);
        // Inserting a 4th evicts the oldest (id 1).
        reg.insert(4, "d");
        assert_eq!(reg.len(), 3);
        assert!(!reg.remove(1));
        assert!(reg.remove(2));
        assert_eq!(reg.len(), 2);
        assert!(reg.remove(3));
        assert!(reg.remove(4));
        assert_eq!(reg.len(), 0);
    }
}
