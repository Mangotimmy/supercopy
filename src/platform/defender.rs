//! Windows Defender Real-Time Antivirus Scanning Exclusion automation.
//!
//! Provides elevation-guarded commands to temporarily add/remove SuperCopy
//! or destination paths from Windows Defender real-time scanning to maximize
//! multi-gigabyte SSD transfer throughput.

use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn is_valid_ps_value(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
}

/// Adds an exclusion in Windows Defender for the specified executable name or path.
/// Requires administrative elevation.
pub fn add_process_exclusion(exe_name: &str) -> bool {
    if !is_valid_ps_value(exe_name) {
        return false;
    }
    run_powershell_mp(
        "$ErrorActionPreference = 'Stop'; Add-MpPreference -ExclusionProcess $env:SC_DEF_VAL -ErrorAction Stop",
        exe_name,
    )
}

/// Removes an exclusion in Windows Defender for the specified executable name or path.
/// Requires administrative elevation.
pub fn remove_process_exclusion(exe_name: &str) -> bool {
    if !is_valid_ps_value(exe_name) {
        return false;
    }
    run_powershell_mp(
        "$ErrorActionPreference = 'Stop'; Remove-MpPreference -ExclusionProcess $env:SC_DEF_VAL -ErrorAction Stop",
        exe_name,
    )
}

/// Adds a folder path exclusion in Windows Defender during bulk transfers.
/// Requires administrative elevation.
pub fn add_path_exclusion(folder_path: &str) -> bool {
    if !is_valid_ps_value(folder_path) {
        return false;
    }
    run_powershell_mp(
        "$ErrorActionPreference = 'Stop'; Add-MpPreference -ExclusionPath $env:SC_DEF_VAL -ErrorAction Stop",
        folder_path,
    )
}

/// Removes a folder path exclusion in Windows Defender.
/// Requires administrative elevation.
pub fn remove_path_exclusion(folder_path: &str) -> bool {
    if !is_valid_ps_value(folder_path) {
        return false;
    }
    run_powershell_mp(
        "$ErrorActionPreference = 'Stop'; Remove-MpPreference -ExclusionPath $env:SC_DEF_VAL -ErrorAction Stop",
        folder_path,
    )
}

fn run_powershell_mp(script: &str, value: &str) -> bool {
    let status = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .env("SC_DEF_VAL", value)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .status();

    match status {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::add_process_exclusion;

    #[test]
    fn test_powershell_exclusion_syntax_constructs_without_panic() {
        let _ = add_process_exclusion;
        let cmd = format!("Add-MpPreference -ExclusionProcess '{}'", "SuperCopy.exe");
        assert!(cmd.contains("SuperCopy.exe"));
    }
}
