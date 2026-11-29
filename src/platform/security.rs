//! Process security, elevation detection, and UAC elevation relaunch.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::core::path_utils::to_wide;

/// Returns true if the current process is running with administrative elevation.
pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE(std::ptr::null_mut());
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// Returns the mandatory integrity RID of the current process (`0x1000` low, `0x2000` medium,
/// `0x3000` high, `0x4000` system).
///
/// A process launched from a low-integrity-labelled directory runs at low integrity even for a
/// standard user, which denies every write to the user profile. Reporting the level turns an
/// otherwise unexplainable `os error 5` into an actionable message.
pub fn process_integrity_rid() -> Option<u32> {
    unsafe {
        let mut token = HANDLE(std::ptr::null_mut());
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buffer = vec![0u8; needed as usize];
        let status = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr() as *mut std::ffi::c_void),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        if status.is_err() {
            return None;
        }
        let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        if sid.is_invalid() {
            return None;
        }
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, (count - 1) as u32))
    }
}

/// Maps an integrity RID to its conventional name.
pub fn integrity_label_name(rid: u32) -> &'static str {
    match rid {
        0x1000 => "low",
        0x2000 => "medium",
        0x3000 => "high",
        0x4000 => "system",
        0x0000..=0x0FFF => "untrusted",
        _ => "unknown",
    }
}

/// Returns `true` when the process runs at low integrity (it cannot write to the user profile).
pub fn is_process_low_integrity() -> bool {
    process_integrity_rid() == Some(0x1000)
}

/// Relaunches the current executable with administrative privileges via UAC `runas`.
pub fn relaunch_elevated(args: &[&str]) -> bool {
    let current_exe = match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().to_string(),
        Err(_) => return false,
    };

    let verb = to_wide("runas");
    let file = to_wide(&current_exe);
    let params_str = args
        .iter()
        .map(|arg| {
            if arg.is_empty() || arg.contains([' ', '\t', '"']) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                (*arg).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let params = to_wide(&params_str);

    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(file.as_ptr()),
            if params_str.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR::from_raw(params.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        res.0 as usize > 32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_elevation_query_does_not_panic() {
        // Just verify it returns a boolean without crashing
        let _ = is_process_elevated();
    }

    #[test]
    fn integrity_query_reports_known_labels() {
        assert_eq!(integrity_label_name(0x1000), "low");
        assert_eq!(integrity_label_name(0x2000), "medium");
        assert_eq!(integrity_label_name(0x3000), "high");
        assert_eq!(integrity_label_name(0x4000), "system");
        match process_integrity_rid() {
            Some(rid) => {
                assert!(
                    [0x1000u32, 0x2000, 0x3000, 0x4000].contains(&rid),
                    "unexpected integrity rid 0x{rid:04X}"
                );
            }
            None => panic!("integrity level must be queryable"),
        }
    }
}
