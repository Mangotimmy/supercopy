//! Per-user Windows startup (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`) helper.
//!
//! Uses standard Win32 Registry APIs (`RegCreateKeyExW`, `RegOpenKeyExW`, `RegQueryValueExW`,
//! `RegSetValueExW`, `RegDeleteValueW`) available since Windows 7 SP1 with zero UAC elevation.

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ,
};

use crate::core::path_utils::to_wide;

/// Per-user Windows Run subkey.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Registry value name for SuperCopy auto-start.
pub const RUN_VALUE_NAME: &str = "SuperCopy";

/// Formats the quoted command line stored under `HKCU\...\Run\SuperCopy`.
pub fn format_run_command(exe: &Path, start_minimized: bool) -> String {
    let raw = exe.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    if start_minimized {
        format!("\"{trimmed}\" --tray")
    } else {
        format!("\"{trimmed}\"")
    }
}

/// Parses an existing Run command back into `(exe_path, start_minimized)`.
pub fn parse_run_command(raw: &str) -> Option<(PathBuf, bool)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (exe_str, rest) = if let Some(after_open) = s.strip_prefix('"') {
        let end = after_open.find('"')?;
        (&after_open[..end], after_open[end + 1..].trim())
    } else if let Some(idx) = s.find(char::is_whitespace) {
        (&s[..idx], s[idx..].trim())
    } else {
        (s, "")
    };
    if exe_str.is_empty() {
        return None;
    }
    let minimized = rest
        .split_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("--tray"));
    Some((PathBuf::from(exe_str), minimized))
}

/// Reads the current `HKCU\...\Run\SuperCopy` value if registered.
pub fn read_registered_command() -> Option<String> {
    let sub_w = to_wide(RUN_SUBKEY);
    let val_w = to_wide(RUN_VALUE_NAME);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub_w.as_ptr()),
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
            PCWSTR::from_raw(val_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if probe.is_err() || size == 0 {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2) + 1];
        let mut read = size;
        let status = RegQueryValueExW(
            key,
            PCWSTR::from_raw(val_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut read),
        );
        let _ = RegCloseKey(key);
        if status.is_err() {
            return None;
        }
        buf.truncate(read as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(String::from_utf16_lossy(&buf))
    }
}

/// Returns `true` if SuperCopy is currently registered to start with Windows for this user.
pub fn is_enabled() -> bool {
    read_registered_command()
        .and_then(|raw| parse_run_command(&raw))
        .is_some()
}

/// Writes or removes `HKCU\...\Run\SuperCopy` for the specified executable path.
pub fn sync_for_exe(exe: &Path, enabled: bool, start_minimized: bool) -> Result<(), String> {
    if !enabled {
        return remove();
    }
    let cmd = format_run_command(exe, start_minimized);
    let sub_w = to_wide(RUN_SUBKEY);
    let val_w = to_wide(RUN_VALUE_NAME);
    let data_w = to_wide(&cmd);
    let mut key = HKEY::default();
    unsafe {
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if status.is_err() {
            return Err(format!("Failed to open HKCU Run key: {status:?}"));
        }
        let bytes = std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2);
        let set_status = RegSetValueExW(
            key,
            PCWSTR::from_raw(val_w.as_ptr()),
            0,
            REG_SZ,
            Some(bytes),
        );
        let _ = RegCloseKey(key);
        if set_status.is_err() {
            return Err(format!("Failed to write HKCU Run value: {set_status:?}"));
        }
    }
    Ok(())
}

/// Writes or removes `HKCU\...\Run\SuperCopy` pointing at `std::env::current_exe()`.
pub fn sync_for_current_exe(enabled: bool, start_minimized: bool) -> Result<(), String> {
    if !enabled {
        return remove();
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed to resolve current executable path: {e}"))?;
    sync_for_exe(&exe, true, start_minimized)
}

/// Removes `HKCU\...\Run\SuperCopy` if present (missing value is treated as success).
pub fn remove() -> Result<(), String> {
    let sub_w = to_wide(RUN_SUBKEY);
    let val_w = to_wide(RUN_VALUE_NAME);
    let mut key = HKEY::default();
    unsafe {
        let open_status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub_w.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut key,
        );
        if open_status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_status.is_err() {
            return Err(format!("Failed to open HKCU Run key for removal: {open_status:?}"));
        }
        let del_status: WIN32_ERROR = RegDeleteValueW(key, PCWSTR::from_raw(val_w.as_ptr()));
        let _ = RegCloseKey(key);
        if del_status.is_ok() || del_status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("Failed to delete HKCU Run value: {del_status:?}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_parse_run_command_with_spaces_and_tray() {
        let exe = Path::new(r"C:\Program Files\SuperCopy\SuperCopy.exe");
        let normal = format_run_command(exe, false);
        assert_eq!(normal, "\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\"");
        assert_eq!(
            parse_run_command(&normal),
            Some((exe.to_path_buf(), false))
        );

        let tray = format_run_command(exe, true);
        assert_eq!(tray, "\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --tray");
        assert_eq!(parse_run_command(&tray), Some((exe.to_path_buf(), true)));
    }

    #[test]
    fn parse_run_command_handles_unquoted_and_empty_inputs() {
        assert_eq!(parse_run_command(""), None);
        assert_eq!(parse_run_command("   "), None);
        assert_eq!(
            parse_run_command(r"C:\Tools\SuperCopy.exe --TRAY"),
            Some((PathBuf::from(r"C:\Tools\SuperCopy.exe"), true))
        );
    }
}
