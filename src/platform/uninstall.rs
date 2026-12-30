//! Shared uninstall flow.
//!
//! Used by the small installed `SuperCopyUninstall.exe` and by the installer's compatibility
//! `--uninstall` path, so both remove exactly the same things. No dialogs live here: the binaries
//! decide how to report the [`UninstallReport`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
    SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

use crate::core::path_utils::to_wide;
use crate::net_transfer::firewall;
use crate::platform::diagnostics;
use crate::platform::shell::ShellIntegration;

/// Registry key written by the installer (`HKCU`, per-user).
pub const UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperCopy";

fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let s = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        s.filter(|p| !p.trim().is_empty()).map(PathBuf::from)
    }
}

/// Desktop shortcut created by the installer (when the option is on).
/// Uses `SHGetKnownFolderPath(FOLDERID_Desktop)` so OneDrive Known Folder Move is respected.
pub fn desktop_shortcut_path() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Desktop)
        .or_else(|| std::env::var("USERPROFILE").ok().map(|p| PathBuf::from(p).join("Desktop")))
        .map(|dir| dir.join("SuperCopy.lnk"))
}

/// Start Menu shortcut created by the installer (when the option is on).
pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Programs)
        .or_else(|| {
            std::env::var("APPDATA").ok().map(|appdata| {
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
            })
        })
        .map(|dir| dir.join("SuperCopy.lnk"))
}

/// Removes stale/duplicate `SuperCopy*.lnk` shortcuts across Per-User, OneDrive, and All-Users
/// Desktop and Start Menu roots so re-installing or upgrading never leaves multiple `.lnk` copies.
pub fn cleanup_duplicate_shortcuts() -> usize {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(p) = known_folder_path(&FOLDERID_Desktop) {
        dirs.push(p);
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        dirs.push(PathBuf::from(profile).join("Desktop"));
    }
    if let Some(p) = known_folder_path(&FOLDERID_PublicDesktop) {
        dirs.push(p);
    }
    if let Some(p) = known_folder_path(&FOLDERID_Programs) {
        dirs.push(p.join("SuperCopy"));
        dirs.push(p);
    }
    if let Some(p) = known_folder_path(&FOLDERID_CommonPrograms) {
        dirs.push(p.join("SuperCopy"));
        dirs.push(p);
    }

    let mut removed = 0usize;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for dir in dirs {
        let key = dir.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("supercopy") && lower.ends_with(".lnk") {
                if std::fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// Outcome of an uninstall run.
#[derive(Debug, Clone, Default)]
pub struct UninstallReport {
    pub log: String,
    pub log_path: Option<PathBuf>,
    pub errors: Vec<String>,
    /// `true` when the detached `cmd.exe` cleanup of the uninstaller was started.
    pub self_delete_scheduled: bool,
}

impl UninstallReport {
    pub fn succeeded(&self) -> bool {
        self.errors.is_empty()
    }
}

fn read_reg_string(subkey: &str, name: &str) -> Option<String> {
    let sub = to_wide(subkey);
    let value_name = to_wide(name);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub.as_ptr()),
            0,
            KEY_READ,
            &mut key,
        )
        .is_err()
        {
            return None;
        }
        let mut size = 0u32;
        let mut kind = REG_SZ;
        let probe = RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if probe.is_err() || size == 0 {
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
            return None;
        }
        let mut buffer = vec![0u16; (size as usize / 2) + 1];
        let mut read = size;
        let status = RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr() as *mut u8),
            Some(&mut read),
        );
        let _ = windows::Win32::System::Registry::RegCloseKey(key);
        if status.is_err() {
            return None;
        }
        buffer.truncate(read as usize / 2);
        while buffer.last() == Some(&0) {
            buffer.pop();
        }
        Some(String::from_utf16_lossy(&buffer))
    }
}

/// Returns `true` when the running uninstaller sits in the directory registered for `SuperCopy`.
///
/// Only the registered installation may remove the shared Start Menu / Desktop shortcuts, the
/// per-user uninstall entry, and the machine-wide firewall rules. A scratch or portable copy
/// removes just its own files.
fn is_registered_install() -> bool {
    let Some(registered) = read_reg_string(UNINSTALL_REG_SUBKEY, "InstallLocation") else {
        return false;
    };
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    let Some(here) = current.parent() else {
        return false;
    };
    registered
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(here.to_string_lossy().trim_end_matches('\\'))
}

/// Schedules deletion of the running uninstaller copy (and its now-empty folder) after this
/// process exits.
///
/// A detached PowerShell child is used instead of a `cmd /c` one-liner: `cmd` cannot wait
/// reliably inside a hidden, console-less process and its quoting rules conflict with Rust's
/// `Command` escaping. PowerShell loops for up to ten seconds, which covers the image being
/// released and an AV/Explorer handle.
///
/// Returns `(launched, command)` so the report records exactly what was scheduled.
fn schedule_self_delete(exe: &Path) -> (bool, String) {
    let dir = exe.parent().unwrap_or(exe);
    let script = "\
        $p = $env:SC_UNINST_EXE; $d = $env:SC_UNINST_DIR; \
        for ($i = 0; $i -lt 40; $i++) { \
          Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue; \
          if (-not (Test-Path -LiteralPath $p)) { \
            Remove-Item -LiteralPath $d -Force -ErrorAction SilentlyContinue; \
            if (-not (Test-Path -LiteralPath $d)) { break } } ; \
          Start-Sleep -Milliseconds 250 }";

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let launched = std::process::Command::new("powershell.exe")
        .env("SC_UNINST_EXE", exe)
        .env("SC_UNINST_DIR", dir)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    (launched, format!("powershell -Command {script}"))
}

/// Only unregister an Explorer extension belonging to this installation.
pub fn unregister_owned_drag_drop(dir: &Path) -> Result<(), String> {
    let dll = dir.join(crate::platform::shell::DRAG_DROP_DLL);
    if read_reg_string(crate::platform::shell::DRAG_DROP_SERVER, "")
        .is_some_and(|registered| registered.eq_ignore_ascii_case(&dll.to_string_lossy()))
    {
        crate::platform::shell::unregister_drag_drop()?;
    }
    Ok(())
}

fn uninstall_drag_drop(dir: &Path, report: &mut UninstallReport) {
    if let Err(error) = unregister_owned_drag_drop(dir) {
        report.errors.push(format!("Explorer right-drag: {error}"));
        return;
    }
    for file in [crate::platform::shell::DRAG_DROP_DLL, "SuperCopyShell.dll.old"] {
        let path = dir.join(file);
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            let wide = to_wide(&path.to_string_lossy());
            use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
            if unsafe { MoveFileExW(PCWSTR(wide.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) }.is_ok() {
                let _ = writeln!(report.log, "explorer_file_remove_on_restart={file}");
            } else {
                report.errors.push(format!("{file}: {error}"));
            }
        }
    }
}

/// Removes the registered installation from `InstallLocation` without self-deleting the caller
/// (used when `SuperCopySetup.exe` in Downloads/Desktop runs Uninstall).
pub fn perform_registered_from_setup() -> UninstallReport {
    let mut report = UninstallReport::default();
    let _ = writeln!(
        report.log,
        "uninstall(setup) start elevated={}",
        crate::platform::security::is_process_elevated()
    );
    let Some(install_loc) = read_reg_string(UNINSTALL_REG_SUBKEY, "InstallLocation") else {
        let _ = writeln!(report.log, "registered_install=false");
        report.errors.push("No registered SuperCopy installation found.".to_owned());
        report.log_path = diagnostics::append_log("SuperCopySetup", &report.log);
        return report;
    };
    let install_dir = PathBuf::from(install_loc.trim_end_matches('\\'));
    uninstall_drag_drop(&install_dir, &mut report);
    let _ = writeln!(report.log, "registered_install_dir=\"{}\"", install_dir.display());
    if let Err(error) = ShellIntegration::uninstall() {
        let _ = writeln!(report.log, "shell_verbs=failed error={error}");
        report.errors.push(format!("shell verbs: {error}"));
    } else {
        let _ = writeln!(report.log, "shell_verbs=removed");
    }
    let cleaned = cleanup_duplicate_shortcuts();
    let _ = writeln!(report.log, "duplicate_shortcuts_cleaned={cleaned}");
    match crate::platform::autostart::remove() {
        Ok(()) => {
            let _ = writeln!(report.log, "autostart_run_entry=removed");
        }
        Err(error) => {
            let _ = writeln!(report.log, "autostart_run_entry=failed error={error}");
        }
    }
    let subkey = to_wide(UNINSTALL_REG_SUBKEY);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR::from_raw(subkey.as_ptr())) };
    let _ = writeln!(report.log, "uninstall_key={status:?}");
    let _ = firewall::remove_all_supercopy_firewall_rules_elevated();
    for file in ["SuperCopy.exe", "SuperCopyUninstall.exe", "SuperCopyCLI.exe"] {
        let p = install_dir.join(file);
        if p.exists() {
            if let Err(e) = std::fs::remove_file(&p) {
                let _ = writeln!(report.log, "remove_file={file} failed error={e}");
                report.errors.push(format!("{file}: {e}"));
            } else {
                let _ = writeln!(report.log, "remove_file={file} removed");
            }
        }
    }
    let _ = std::fs::remove_dir(&install_dir);
    report.log_path = diagnostics::append_log("SuperCopySetup", &report.log);
    report
}

/// Removes the installed copy: shell verbs, shortcuts, uninstall entry, firewall rules, files, and
/// finally the running uninstaller itself.
pub fn perform() -> UninstallReport {
    let mut report = UninstallReport::default();
    let _ = writeln!(
        report.log,
        "uninstall start elevated={}",
        crate::platform::security::is_process_elevated()
    );

    let registered = is_registered_install();
    let _ = writeln!(report.log, "registered_install={registered}");

    if registered {
        if let Err(error) = ShellIntegration::uninstall() {
            let _ = writeln!(report.log, "shell_verbs=failed error={error}");
            report.errors.push(format!("shell verbs: {error}"));
        } else {
            let _ = writeln!(report.log, "shell_verbs=removed");
        }
        let cleaned = cleanup_duplicate_shortcuts();
        let _ = writeln!(report.log, "duplicate_shortcuts_cleaned={cleaned}");
        for (label, path) in [
            ("desktop", desktop_shortcut_path()),
            ("start_menu", start_menu_shortcut_path()),
        ] {
            let Some(path) = path else { continue };
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    let _ = writeln!(report.log, "{label}_shortcut=removed \"{}\"", path.display());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let _ = writeln!(report.log, "{label}_shortcut=absent");
                }
                Err(error) => {
                    let _ = writeln!(report.log, "{label}_shortcut=failed error={error}");
                    report.errors.push(format!("{label} shortcut: {error}"));
                }
            }
        }

        let subkey = to_wide(UNINSTALL_REG_SUBKEY);
        let status = unsafe {
            RegDeleteTreeW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(subkey.as_ptr()),
            )
        };
        let _ = writeln!(report.log, "uninstall_key={status:?}");
        match crate::platform::autostart::remove() {
            Ok(()) => {
                let _ = writeln!(report.log, "autostart_run_entry=removed");
            }
            Err(error) => {
                let _ = writeln!(report.log, "autostart_run_entry=failed error={error}");
            }
        }

        // Best effort: needs elevation, and the caller may be a standard user.
        match firewall::remove_all_supercopy_firewall_rules_elevated() {
            Ok(count) => {
                let _ = writeln!(report.log, "firewall_rules_removed={count}");
            }
            Err(error) => {
                let _ = writeln!(report.log, "firewall_rules=failed error={error}");
            }
        }
    } else {
        let _ = writeln!(
            report.log,
            "shared_state=skipped (this copy is not the registered installation)"
        );
    }

    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            if registered {
                uninstall_drag_drop(dir, &mut report);
            }
            let app = dir.join("SuperCopy.exe");
            if app.exists() {
                match std::fs::remove_file(&app) {
                    Ok(()) => {
                        let _ = writeln!(report.log, "app_exe=removed \"{}\"", app.display());
                    }
                    Err(error) => {
                        let _ = writeln!(report.log, "app_exe=failed error={error}");
                        report.errors.push(format!("SuperCopy.exe: {error}"));
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&current);
        let (launched, command) = schedule_self_delete(&current);
        report.self_delete_scheduled = launched;
        let _ = writeln!(
            report.log,
            "self_delete_scheduled={launched} \"{}\"",
            current.display()
        );
        let _ = writeln!(report.log, "self_delete_command={command}");
        if !launched {
            report
                .errors
                .push("could not schedule self-deletion (cmd.exe was not launched)".to_string());
        }
    }

    report.log_path = diagnostics::append_log("SuperCopySetup", &report.log);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_paths_are_under_known_roots() {
        if let Some(path) = desktop_shortcut_path() {
            assert!(path.ends_with("Desktop\\SuperCopy.lnk"));
        }
        if let Some(path) = start_menu_shortcut_path() {
            assert!(path.ends_with("Programs\\SuperCopy.lnk"));
            assert!(path.to_string_lossy().contains("Start Menu"));
        }
    }

    #[test]
    fn registered_check_is_false_for_a_missing_entry() {
        // The test binary never installs itself, so no entry points at its directory.
        assert!(!is_registered_install());
    }
}
