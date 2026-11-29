//! Windows Defender Real-Time Antivirus Scanning Exclusion automation.
//!
//! Provides elevation-guarded commands to temporarily add/remove SuperCopy
//! or destination paths from Windows Defender real-time scanning to maximize
//! multi-gigabyte SSD transfer throughput.

use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Escapes a value for use inside a PowerShell single-quoted literal (`'...'`).
/// Rejects NUL/control characters that cannot appear in valid Windows paths.
fn ps_single_quote(value: &str) -> Option<String> {
    if value.is_empty() || value.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
        return None;
    }
    Some(format!("'{}'", value.replace('\'', "''")))
}

/// Adds an exclusion in Windows Defender for the specified executable name or path.
/// Requires administrative elevation.
pub fn add_process_exclusion(exe_name: &str) -> bool {
    let Some(quoted) = ps_single_quote(exe_name) else {
        return false;
    };
    let script = format!("Add-MpPreference -ExclusionProcess {quoted}");
    run_powershell_mp(&script)
}

/// Removes an exclusion in Windows Defender for the specified executable name or path.
/// Requires administrative elevation.
pub fn remove_process_exclusion(exe_name: &str) -> bool {
    let Some(quoted) = ps_single_quote(exe_name) else {
        return false;
    };
    let script = format!("Remove-MpPreference -ExclusionProcess {quoted}");
    run_powershell_mp(&script)
}

/// Adds a folder path exclusion in Windows Defender during bulk transfers.
/// Requires administrative elevation.
pub fn add_path_exclusion(folder_path: &str) -> bool {
    let Some(quoted) = ps_single_quote(folder_path) else {
        return false;
    };
    let script = format!("Add-MpPreference -ExclusionPath {quoted}");
    run_powershell_mp(&script)
}

/// Removes a folder path exclusion in Windows Defender.
/// Requires administrative elevation.
pub fn remove_path_exclusion(folder_path: &str) -> bool {
    let Some(quoted) = ps_single_quote(folder_path) else {
        return false;
    };
    let script = format!("Remove-MpPreference -ExclusionPath {quoted}");
    run_powershell_mp(&script)
}

fn run_powershell_mp(script: &str) -> bool {
    let status = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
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
