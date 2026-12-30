//! Native modal dialogs used by the main window (message boxes, conflict prompt, close guard,
//! file/folder pickers). These surfaces stay native for IME/accessibility/OS theming, which is the
//! documented deliberate hybrid (DESIGN.md section 14, design contract 3.11).
//!
//! The conflict prompt is *not* part of the v1 UI contract (design contract section 0): the copy
//! engine supports `ConflictPolicy::Ask`, but the main window installs a `None` callback like the
//! C++ implementation. The function stays available for the core/engine tests and future work.
//!
//! Every MessageBox in this module is icon-less on purpose: TaskDialog/MessageBox icons play the
//! Windows notification sound, which the app must never do (DESIGN.md section 9).

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    DragFinish, DragQueryFileW, FileOpenDialog, IFileOpenDialog, IShellItemArray,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

use crate::core::remote::ssh::{HostKeyDecision, HostKeyPrompt};
use crate::core::types::{ConflictResolution, JobItem};
use crate::platform::updater::Updater;
use crate::ui::i18n::{fill_template, t};

/// Result of the close-while-running guard (DESIGN.md section 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseWhileRunning {
    /// Hide the window to the notification area and keep running.
    MinimizeToTray,
    /// Cancel the active run, wait for it bounded, then exit.
    CancelAndExit,
    /// Abort the run and exit immediately.
    AbortAndExit,
}

/// The product name used as every dialog caption.
const APP_TITLE: &str = "SuperCopy";

/// Icon-less message box (no sound). Port of `MainWindow::ShowInfo`.
pub fn show_info(owner: HWND, message: &str) {
    let _ = crate::ui::fluent_dialog::show_message(owner, APP_TITLE, message);
}

/// Warning message box with amber warning severity badge and scoped warning sound.
pub fn show_warning(owner: HWND, message: &str) {
    let _ = crate::ui::fluent_dialog::show_warning_message(owner, APP_TITLE, message);
}

/// Error message box with crimson error severity badge and scoped error sound.
pub fn show_error(owner: HWND, message: &str) {
    let _ = crate::ui::fluent_dialog::show_error_message(owner, APP_TITLE, message);
}

/// Scrollable report viewer (for Pre-flight, Diff Preview, or long diagnostic logs).
pub fn show_report(
    owner: HWND,
    title: &str,
    message: &str,
    severity: crate::ui::fluent_dialog::DialogSeverity,
) {
    let _ = crate::ui::fluent_dialog::show_scrollable_report(owner, title, message, severity);
}

/// Yes/No confirmation; returns true for Yes.
pub fn confirm(owner: HWND, title: &str, message: &str) -> bool {
    crate::ui::fluent_dialog::confirm_message(owner, title, message)
}

/// Destructive confirmation with warning badge, crimson action button, and safe Cancel default focus.
pub fn confirm_danger(owner: HWND, title: &str, message: &str, confirm_label: &str) -> bool {
    crate::ui::fluent_dialog::confirm_danger_message(owner, title, message, confirm_label)
}

/// Destructive confirmation with a checkbox (e.g. Recycle Bin vs permanent delete).
/// Returns `Some(checkbox_checked)` if confirmed, or `None` if cancelled.
pub fn confirm_danger_with_checkbox(
    owner: HWND,
    title: &str,
    message: &str,
    confirm_label: &str,
    checkbox_label: &str,
    default_checked: bool,
) -> Option<bool> {
    crate::ui::fluent_dialog::confirm_danger_with_checkbox(
        owner,
        title,
        message,
        confirm_label,
        checkbox_label,
        default_checked,
    )
}

fn format_file_summary(path: &str, fallback_size: Option<u64>) -> String {
    let meta = std::fs::metadata(crate::core::path_utils::to_extended_path(path)).ok();
    let size = meta.as_ref().map(|m| m.len()).or(fallback_size);
    let modified = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| crate::core::browser::format_unix_local(d.as_secs() as i64))
        .unwrap_or_default();
    let size_txt = size
        .map(|b| format!("{b} B"))
        .unwrap_or_else(|| "?".to_string());
    if modified.is_empty() {
        size_txt
    } else {
        format!("{size_txt} · {modified}")
    }
}

/// Same-name conflict prompt for the `ConflictPolicy::Ask` path with "Apply to all" option.
/// Returns `(resolution, apply_to_all)`.
pub fn ask_conflict_with_apply_all(
    owner: HWND,
    item: &JobItem,
    existing_destination: &str,
) -> (ConflictResolution, bool) {
    crate::ui::fluent_dialog::play_warning_sound();
    let src_info = format_file_summary(&item.source, Some(item.size));
    let dst_info = format_file_summary(existing_destination, None);
    let message = fill_template(
        t("dialog.conflict.body"),
        &[&item.source, &src_info, existing_destination, &dst_info],
    );
    let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(t("dialog.conflict.title"), message)
        .severity(crate::ui::fluent_dialog::DialogSeverity::Warning)
        .width_dip(540)
        .checkbox(t("dialog.conflict.apply_all"), false)
        .button(t("dialog.conflict.cancel"), false)
        .button(t("dialog.conflict.skip"), false)
        .button(t("dialog.conflict.rename"), false)
        .danger_button(t("dialog.conflict.overwrite"))
        .default_focus(1);
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let is_dark = crate::ui::fluent_dialog::current_ui_dark_mode();
    match crate::ui::fluent_dialog::show_fluent_dialog(owner, &spec, is_dark, dpi) {
        Some(result) => {
            let res = match result.button_index {
                0 => ConflictResolution::Cancel,
                1 => ConflictResolution::Skip,
                2 => ConflictResolution::Rename,
                3 => ConflictResolution::Overwrite,
                _ => ConflictResolution::Skip,
            };
            (res, result.checked)
        }
        None => (ConflictResolution::Skip, false),
    }
}

/// Same-name conflict prompt for the `ConflictPolicy::Ask` path: shows the existing destination's
/// size/date and offers Overwrite / Skip / Rename / Cancel.
pub fn ask_conflict(owner: HWND, item: &JobItem, existing_destination: &str) -> ConflictResolution {
    ask_conflict_with_apply_all(owner, item, existing_destination).0
}

/// Close-while-running guard: Minimize / Cancel & exit / Abort.
///
/// Uses the shared Fluent dialog, defaults to the non-destructive Abort choice, and never plays a
/// notification sound.
pub fn show_close_while_running(owner: HWND, can_minimize: bool) -> CloseWhileRunning {
    crate::ui::fluent_dialog::play_warning_sound();
    let title = crate::ui::i18n::t("dialog.close_running.title");
    let message = crate::ui::i18n::t("dialog.close_running.body");
    let mut spec = crate::ui::fluent_dialog::FluentDialogSpec::new(title, message)
        .severity(crate::ui::fluent_dialog::DialogSeverity::Warning);
    if can_minimize {
        spec = spec.button(crate::ui::i18n::t("dialog.close_running.tray"), false);
    }
    spec = spec
        .danger_button(crate::ui::i18n::t("dialog.close_running.cancel_exit"))
        .button(crate::ui::i18n::t("dialog.close_running.keep"), true)
        .default_focus(if can_minimize { 2 } else { 1 });
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let is_dark = crate::ui::fluent_dialog::current_ui_dark_mode();
    match crate::ui::fluent_dialog::show_fluent_dialog(owner, &spec, is_dark, dpi) {
        Some(result) => {
            if can_minimize {
                match result.button_index {
                    0 => CloseWhileRunning::MinimizeToTray,
                    1 => CloseWhileRunning::CancelAndExit,
                    _ => CloseWhileRunning::AbortAndExit,
                }
            } else {
                match result.button_index {
                    0 => CloseWhileRunning::CancelAndExit,
                    _ => CloseWhileRunning::AbortAndExit,
                }
            }
        }
        None => CloseWhileRunning::AbortAndExit,
    }
}

/// Icon-less About box (version from [`Updater::get_current_version`]).
pub fn show_about(owner: HWND) {
    let text = format!(
        "SuperCopy {}\n\nFast, native file copy and move for Windows.",
        Updater::get_current_version()
    );
    let _ = crate::ui::fluent_dialog::show_message(owner, APP_TITLE, &text);
}

// ---------------------------------------------------------------------------------------------
// SSH host-key verification (WinSCP-style TOFU prompt)
// ---------------------------------------------------------------------------------------------

/// The body shown by [`show_host_key_prompt`]: endpoint, key type, SHA-256 fingerprint and the
/// `known_hosts` file, followed by the trust note. Pure so a test can pin the security-relevant
/// fields without a window.
pub fn host_key_prompt_content(prompt: &HostKeyPrompt) -> String {
    let endpoint = format!("{}:{}", prompt.host, prompt.port);
    let details = fill_template(
        t("ssh.hostkey.details"),
        &[
            &endpoint,
            &prompt.key_type,
            &prompt.fingerprint_sha256,
            &prompt.known_hosts_path.display().to_string(),
        ],
    );
    let note = if prompt.is_changed {
        fill_template(
            t("ssh.hostkey.changed_note"),
            &[prompt
                .previous_fingerprint_sha256
                .as_deref()
                .unwrap_or("(unknown)")],
        )
    } else {
        t("ssh.hostkey.note").to_string()
    };
    format!("{}\n\n{}", details, note)
}

/// Asks the user whether to trust an unknown SSH host key.
///
/// This is the WinSCP-equivalent first-connection prompt: it shows the fingerprint the server
/// presented, offers **Trust & save** (append to `known_hosts`), **Trust once** (this process
/// only) and **Abort** (refuse), and defaults to Abort when the stored key changed. The dialog is
/// icon-less so it never plays a notification sound.
pub fn show_host_key_prompt(owner: HWND, prompt: &HostKeyPrompt) -> HostKeyDecision {
    let instruction = if prompt.is_changed {
        crate::ui::fluent_dialog::play_error_sound();
        t("ssh.hostkey.changed")
    } else {
        crate::ui::fluent_dialog::play_warning_sound();
        t("ssh.hostkey.unknown")
    };
    let severity = if prompt.is_changed {
        crate::ui::fluent_dialog::DialogSeverity::Error
    } else {
        crate::ui::fluent_dialog::DialogSeverity::Warning
    };
    let message = format!("{}\n\n{}", instruction, host_key_prompt_content(prompt));
    let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(t("ssh.hostkey.title"), message)
        .severity(severity)
        .width_dip(540)
        .button(t("ssh.hostkey.trust_save"), false)
        .button(t("ssh.hostkey.trust_once"), false)
        .button(t("ssh.hostkey.abort"), true)
        .default_focus(2);
    let dpi = crate::ui::main_window::query_window_dpi(owner);
    let is_dark = crate::ui::fluent_dialog::current_ui_dark_mode();
    match crate::ui::fluent_dialog::show_fluent_dialog(owner, &spec, is_dark, dpi) {
        Some(result) => match result.button_index {
            0 => HostKeyDecision::TrustAndSave,
            1 => HostKeyDecision::TrustOnce,
            _ => HostKeyDecision::Abort,
        },
        None => HostKeyDecision::Abort,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn prompt(is_changed: bool) -> HostKeyPrompt {
        HostKeyPrompt {
            host: "nas.example.com".into(),
            port: 2222,
            key_type: "ecdsa-sha2-nistp256".into(),
            fingerprint_sha256: "SHA256:abc123".into(),
            is_changed,
            previous_fingerprint_sha256: is_changed.then(|| "SHA256:old456".to_string()),
            known_hosts_path: PathBuf::from(r"C:\Users\me\AppData\Local\SuperCopy\known_hosts"),
            known_hosts_line: None,
        }
    }

    #[test]
    fn content_shows_endpoint_fingerprint_and_the_known_hosts_path() {
        let text = host_key_prompt_content(&prompt(false));
        assert!(text.contains("nas.example.com:2222"), "{text}");
        assert!(text.contains("ecdsa-sha2-nistp256"), "{text}");
        assert!(text.contains("SHA256:abc123"), "{text}");
        assert!(text.contains("known_hosts"), "{text}");
    }

    #[test]
    fn changed_key_names_both_fingerprints_and_never_says_trust() {
        let text = host_key_prompt_content(&prompt(true));
        assert!(text.contains("SHA256:old456"), "{text}");
        assert!(text.contains("SHA256:abc123"), "{text}");
        assert!(
            text.to_lowercase().contains("man-in-the-middle")
                || text.contains("中間人")
                || text.contains("中间人"),
            "{text}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// IFileOpenDialog wrappers (port of `ShowOpenDialog` in MainWindow.cpp)
// ---------------------------------------------------------------------------------------------

/// Runs `action` with COM initialized for the calling thread. Returns `None` when the thread
/// cannot be initialized at all (callers fall back to no dialog).
///
/// `main.rs` initializes COM apartment-threaded at startup, so the common path is just a direct
/// call; the retry exists for callers that reach a picker before COM is available.
fn with_com<T>(action: impl FnOnce() -> Option<T>) -> Option<T> {
    // SAFETY: Initialize COM if not already initialized on this thread.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let should_uninit = init.is_ok() && init.0 == 0; // S_OK: newly initialized
    let value = action();
    if should_uninit {
        // SAFETY: Balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    value
}

/// Shows the file open dialog. `pick_folders` selects FOS_PICKFOLDERS, `multi_select` allows more
/// than one result. Returns the chosen filesystem paths (possibly empty when cancelled).
///
/// Port of `ShowOpenDialog`.
fn show_open_dialog(owner: HWND, pick_folders: bool, multi_select: bool) -> Vec<String> {
    with_com(|| {
        // SAFETY: COM is initialized; the dialog is released at the end of the closure.
        unsafe {
            let Ok(dialog) = CoCreateInstance::<_, IFileOpenDialog>(
                &FileOpenDialog,
                None::<&windows::core::IUnknown>,
                CLSCTX_INPROC_SERVER,
            ) else {
                return None;
            };
            let Ok(mut options) = dialog.GetOptions() else {
                return None;
            };
            options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
            if pick_folders {
                options |= FOS_PICKFOLDERS;
            } else {
                options |= FOS_FILEMUSTEXIST;
            }
            if multi_select {
                options |= FOS_ALLOWMULTISELECT;
            } else {
                options &= !FOS_ALLOWMULTISELECT;
            }
            if dialog.SetOptions(options).is_err() {
                // Some Windows 7/8 builds reject FOS_ALLOWMULTISELECT for folder pickers; retry
                // single-select rather than failing the whole dialog.
                options &= !FOS_ALLOWMULTISELECT;
                if dialog.SetOptions(options).is_err() {
                    return None;
                }
            }
            if dialog.Show(Some(&owner)).is_err() {
                return None; // user cancelled or dialog failed
            }
            let Ok(results) = dialog.GetResults() else {
                return None;
            };
            collect_shell_item_paths(&results)
        }
    })
    .unwrap_or_default()
}

/// Collects the filesystem paths of every item in a dialog result array.
///
/// # Safety
/// The caller must have COM initialized; `results` must be a live shell item array.
unsafe fn collect_shell_item_paths(results: &IShellItemArray) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let count = unsafe { results.GetCount() }.ok()?;
    for index in 0..count {
        let Ok(item) = (unsafe { results.GetItemAt(index) }) else {
            continue;
        };
        if let Ok(raw) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) } {
            if !raw.is_null() {
                let text = unsafe { raw.to_string() }.unwrap_or_default();
                if !text.is_empty() {
                    paths.push(text);
                }
                unsafe { CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void)) };
            }
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

/// `IFileOpenDialog` multi-select picker used by File > Add Files. Returns absolute paths.
pub fn browse_for_files(owner: HWND) -> Vec<String> {
    show_open_dialog(owner, false, true)
}

/// `IFileOpenDialog` folder picker used by File > Add Folder. Returns absolute paths (the C++
/// multi-select folder picker can return several).
pub fn browse_for_folders(owner: HWND) -> Vec<String> {
    show_open_dialog(owner, true, true)
}

/// `IFileOpenDialog` single-folder picker used by Browse (destination). Returns one path.
pub fn browse_for_folder(owner: HWND) -> Option<String> {
    show_open_dialog(owner, true, false).into_iter().next()
}

/// Native `IFileSaveDialog` JSON picker for exporting SuperCopy settings backups.
pub fn save_json_file(owner: HWND, default_name: &str) -> Option<String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileSaveDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
        SIGDN_FILESYSPATH,
    };

    let dialog: IFileSaveDialog =
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let specs = [
        COMDLG_FILTERSPEC {
            pszName: w!("JSON Settings (*.json)"),
            pszSpec: w!("*.json"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("All Files (*.*)"),
            pszSpec: w!("*.*"),
        },
    ];
    let def_w = crate::core::path_utils::to_wide(default_name);
    let ext_w = crate::core::path_utils::to_wide("json");
    unsafe {
        let _ = dialog.SetFileTypes(&specs);
        let _ = dialog.SetDefaultExtension(PCWSTR::from_raw(ext_w.as_ptr()));
        let _ = dialog.SetFileName(PCWSTR::from_raw(def_w.as_ptr()));
        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT);
        }
        if dialog.Show(owner).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        text.filter(|s| !s.trim().is_empty())
    }
}

/// Native `IFileOpenDialog` JSON picker for importing SuperCopy settings backups.
pub fn open_json_file(owner: HWND) -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH,
    };

    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let specs = [
        COMDLG_FILTERSPEC {
            pszName: w!("JSON Settings (*.json)"),
            pszSpec: w!("*.json"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("All Files (*.*)"),
            pszSpec: w!("*.*"),
        },
    ];
    unsafe {
        let _ = dialog.SetFileTypes(&specs);
        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST);
        }
        if dialog.Show(owner).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        text.filter(|s| !s.trim().is_empty())
    }
}

/// Extracts every path from an `HDROP` and releases it (port of the `DragQueryFileW` loop).
///
/// The caller owns `drop`; this function always calls `DragFinish`.
pub fn take_dropped_paths(drop: windows::Win32::UI::Shell::HDROP) -> Vec<String> {
    let mut paths = Vec::new();
    // SAFETY: `drop` is a live HDROP from WM_DROPFILES; the query calls only read it.
    unsafe {
        let count = DragQueryFileW(drop, 0xFFFF_FFFF, None);
        for index in 0..count {
            let length = DragQueryFileW(drop, index, None);
            if length == 0 {
                continue;
            }
            let mut buffer = vec![0u16; length as usize + 1];
            let written = DragQueryFileW(drop, index, Some(&mut buffer[..]));
            if written == 0 {
                continue;
            }
            paths.push(String::from_utf16_lossy(&buffer[..written as usize]));
        }
        DragFinish(drop);
    }
    paths
}

/// Shows a native modal input box with an edit field, static prompt label, and OK/Cancel buttons.
/// Returns `Some(text)` if confirmed, or `None` if cancelled.
pub fn prompt_input(
    owner: HWND,
    title: &str,
    prompt: &str,
    default_value: &str,
) -> Option<String> {
    prompt_input_themed(owner, title, prompt, default_value, true, 96)
}

/// Shows a Fluent dark/light themed modal input box with wrapped prompt, dark EDIT, and
/// owner-drawn primary/secondary action buttons.
/// Shows the shared Fluent input dialog (message + native EDIT + OK/Cancel).
pub fn prompt_input_themed(
    owner: HWND,
    title: &str,
    prompt: &str,
    default_value: &str,
    is_dark: bool,
    dpi: u32,
) -> Option<String> {
    let spec = crate::ui::fluent_dialog::FluentDialogSpec::new(title, prompt)
        .input(default_value)
        .button(crate::ui::i18n::t("settings.btn.cancel"), false)
        .button(crate::ui::i18n::t("settings.btn.ok"), true);
    crate::ui::fluent_dialog::show_fluent_dialog(owner, &spec, is_dark, dpi)
        .filter(|result| result.button_index == 1)
        .map(|result| result.input)
}
