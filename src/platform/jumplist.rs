//! Windows Taskbar Jump List (`ICustomDestinationList`) quick-task registration.
//!
//! Registers localized taskbar right-click quick tasks (New Transfer, LAN Transfer,
//! Remote Sites, History, Settings) bound to the same AppUserModelID as [`crate::platform::toast`].

use windows::core::{Interface, PROPVARIANT, PCWSTR};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};

use crate::platform::toast::APP_USER_MODEL_ID;

/// `PKEY_Title` (`FMTID_SummaryInformation`, PID 2) — the visible label of a Jump List task.
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9),
    pid: 2,
};

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Registers the taskbar right-click Jump List tasks for SuperCopy.
///
/// Each tuple is `(localized_title, cli_arguments)`, e.g. `("LAN Transfer", "--tab lan")`.
/// Errors are logged and ignored so non-Explorer or restricted environments never fail startup.
pub fn register_jump_list(tasks: &[(&str, &str)]) {
    if tasks.is_empty() {
        return;
    }
    if let Err(err) = register_jump_list_inner(tasks) {
        crate::platform::console::log_event(
            "JUMPLIST",
            &format!("Taskbar Jump List registration skipped: {err}"),
        );
    }
}

fn register_jump_list_inner(tasks: &[(&str, &str)]) -> windows::core::Result<()> {
    let exe_path = std::env::current_exe()
        .map_err(|_| windows::core::Error::from_win32())?;
    let exe_str = exe_path.to_string_lossy();
    let exe_w = to_wide(&exe_str);
    let aumid_w = to_wide(APP_USER_MODEL_ID);

    unsafe {
        let dest_list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        dest_list.SetAppID(PCWSTR::from_raw(aumid_w.as_ptr()))?;

        let mut max_slots: u32 = 0;
        let _removed: IObjectArray = dest_list.BeginList(&mut max_slots)?;

        let collection: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;

        for &(title, args) in tasks {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let args_w = to_wide(args);
            let title_w = to_wide(title);
            link.SetPath(PCWSTR::from_raw(exe_w.as_ptr()))?;
            link.SetArguments(PCWSTR::from_raw(args_w.as_ptr()))?;
            link.SetDescription(PCWSTR::from_raw(title_w.as_ptr()))?;
            link.SetIconLocation(PCWSTR::from_raw(exe_w.as_ptr()), 0)?;

            let store: IPropertyStore = link.cast()?;
            let prop_title = PROPVARIANT::from(title);
            store.SetValue(&PKEY_TITLE, &prop_title)?;
            store.Commit()?;

            collection.AddObject(&link)?;
        }

        let tasks_array: IObjectArray = collection.cast()?;
        dest_list.AddUserTasks(&tasks_array)?;
        dest_list.CommitList()?;
    }
    Ok(())
}
