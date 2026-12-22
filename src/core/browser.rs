//! UI-free local (and UNC) directory enumeration for the file browser page.

use crate::core::path_utils::to_extended_path;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_BROWSER_LIMIT: usize = 50_000;

/// Formats a byte size into a human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: String,
    pub modified_ts: i64,
    pub is_hidden: bool,
}

/// Returns `true` for dot-prefixed entries (`.Encrypted`, `.shortcut-targets-by-id`) and `#recycle`.
pub fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("#recycle")
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts a UTC calendar timestamp (`YYYY-MM-DD HH:MM:SS`) into Unix epoch seconds.
pub fn unix_secs_from_ymd_hms(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<i64> {
    if !(1601..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let sec = second.min(59) as i64;
    let y = (year as i64) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = (if month > 2 { month - 3 } else { month + 9 }) as u64;
    let doy = (153 * m_adj + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    Some(days * 86_400 + (hour as i64) * 3_600 + (minute as i64) * 60 + sec)
}

/// Formats Unix epoch seconds into local time `YYYY-MM-DD HH:mm` using Win32 TZ/DST rules.
pub fn format_unix_local(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    let ticks = (unix_secs as u64)
        .saturating_add(11_644_473_600)
        .saturating_mul(10_000_000);
    let utc_ft = windows::Win32::Foundation::FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc_st = windows::Win32::Foundation::SYSTEMTIME::default();
    let mut local_st = windows::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: `utc_ft`, `utc_st`, and `local_st` are stack-allocated structs valid for the calls.
    unsafe {
        if windows::Win32::System::Time::FileTimeToSystemTime(&utc_ft, &mut utc_st).is_ok() {
            let st = if windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime(
                None,
                &utc_st,
                &mut local_st,
            )
            .is_ok()
            {
                local_st
            } else {
                utc_st
            };
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
            );
        }
    }
    String::new()
}

/// Converts a `SystemTime` to Unix epoch seconds (0 if before epoch).
pub fn system_time_to_unix(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Formats a `SystemTime` as `YYYY-MM-DD HH:mm` in local time.
pub fn format_system_time(time: SystemTime) -> String {
    format_unix_local(system_time_to_unix(time))
}

/// Lists a local or UNC directory, sorting directories first then case-insensitively by name.
/// Returns `(entries, truncated)` when the directory has more than `limit` entries.
pub fn list_local_dir(path: &str, limit: usize) -> Result<(Vec<BrowserEntry>, bool), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Directory path is empty".to_string());
    }
    let query_path = to_extended_path(trimmed);
    let read_dir = std::fs::read_dir(&query_path)
        .or_else(|_| std::fs::read_dir(trimmed))
        .map_err(|e| format!("Failed to read '{}': {}", trimmed, e))?;

    let cap = limit.max(1);
    let mut entries = Vec::new();
    let mut truncated = false;

    for item in read_dir {
        let Ok(entry) = item else {
            continue;
        };
        if entries.len() >= cap {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        let full_path = if trimmed.ends_with('\\') || trimmed.ends_with('/') {
            format!("{}{}", trimmed, name)
        } else {
            format!("{}\\{}", trimmed, name)
        };
        let file_type = entry.file_type().ok();
        let meta = entry.metadata().ok();
        #[cfg(windows)]
        let win_attrs = {
            use std::os::windows::fs::MetadataExt;
            meta.as_ref().map(|m| m.file_attributes()).unwrap_or(0)
        };
        #[cfg(not(windows))]
        let win_attrs = 0u32;
        let is_hidden = (win_attrs & 0x2) != 0 || (win_attrs & 0x4) != 0 || is_hidden_name(&name);
        let is_dir = file_type.as_ref().map(|t| t.is_dir()).unwrap_or(false)
            || meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };
        let modified_ts = meta
            .and_then(|m| m.modified().ok())
            .map(system_time_to_unix)
            .unwrap_or(0);
        let modified = format_unix_local(modified_ts);

        entries.push(BrowserEntry {
            name,
            path: full_path,
            is_dir,
            size,
            modified,
            modified_ts,
            is_hidden,
        });
    }

    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));

    Ok((entries, truncated))
}

/// Returns the parent directory of a local or UNC path, stopping at drive root (`C:\`) or UNC share (`\\server\share`).
pub fn parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("\\\\") {
        let rest = trimmed.trim_start_matches('\\').trim_end_matches('\\');
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.len() <= 2 {
            return None;
        }
        return Some(format!("\\\\{}", parts[..parts.len() - 1].join("\\")));
    }
    // Drive root like "C:\" or "C:"
    let bytes = trimmed.as_bytes();
    if bytes.len() <= 3 && bytes.get(1) == Some(&b':') {
        return None;
    }
    let p = Path::new(trimmed);
    let parent = p.parent()?;
    let s = parent.to_string_lossy().into_owned();
    if s.is_empty() {
        None
    } else if s.len() == 2 && s.as_bytes().get(1) == Some(&b':') {
        Some(format!("{}\\", s))
    } else {
        Some(s)
    }
}

/// Validates a single file/folder leaf name against reserved/illegal Windows/POSIX characters.
pub fn validate_entry_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Name cannot be empty, '.', or '..'.".to_string());
    }
    const FORBIDDEN: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    if trimmed.chars().any(|c| FORBIDDEN.contains(&c) || c.is_control()) {
        return Err("Name contains invalid characters (\\ / : * ? \" < > |).".to_string());
    }
    Ok(trimmed)
}

/// Joins a local or UNC directory path with a child segment.
pub fn join_local_path(base: &str, child: &str) -> String {
    let b = base.trim();
    let c = child.trim_start_matches(['\\', '/']);
    if b.is_empty() {
        c.to_string()
    } else if c.is_empty() {
        b.to_string()
    } else if b.ends_with('\\') || b.ends_with('/') {
        format!("{}{}", b, c)
    } else {
        format!("{}\\{}", b, c)
    }
}

/// Creates a directory inside `parent` and returns the created path.
pub fn create_local_dir(parent: &str, name: &str) -> Result<String, String> {
    let valid = validate_entry_name(name)?;
    let trimmed_parent = parent.trim();
    if trimmed_parent.is_empty() {
        return Err("Parent folder path is empty.".to_string());
    }
    let full = join_local_path(trimmed_parent, valid);
    std::fs::create_dir(&full)
        .map_err(|e| format!("Failed to create folder '{}': {}", full, e))?;
    Ok(full)
}

/// Renames an existing local file or folder to `new_name` in its parent directory.
pub fn rename_local_entry(old_path: &str, new_name: &str) -> Result<String, String> {
    let valid = validate_entry_name(new_name)?;
    let trimmed_old = old_path.trim();
    let Some(parent) = parent_dir(trimmed_old) else {
        return Err("Root paths cannot be renamed.".to_string());
    };
    let new_path = join_local_path(&parent, valid);
    if new_path.eq_ignore_ascii_case(trimmed_old) && new_path == trimmed_old {
        return Ok(new_path);
    }
    std::fs::rename(trimmed_old, &new_path)
        .map_err(|e| format!("Failed to rename '{}': {}", trimmed_old, e))?;
    Ok(new_path)
}

/// Deletes a local file or directory permanently (recursively for directories).
pub fn delete_local_entry(path: &str, is_dir: bool) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || parent_dir(trimmed).is_none() {
        return Err("Root paths cannot be deleted.".to_string());
    }
    let actual_dir = is_dir || Path::new(trimmed).is_dir();
    if actual_dir {
        std::fs::remove_dir_all(trimmed)
            .map_err(|e| format!("Failed to delete folder '{}': {}", trimmed, e))
    } else {
        std::fs::remove_file(trimmed)
            .map_err(|e| format!("Failed to delete file '{}': {}", trimmed, e))
    }
}

/// Moves a local file or directory to the Windows Recycle Bin (`SHFileOperationW` with
/// `FOF_ALLOWUNDO`). Compatible with Windows 7 SP1 through Windows 11.
///
/// Refuses root paths and UNC network shares (which Windows Recycle Bin cannot recover).
pub fn recycle_local_entry(path: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
        SHFILEOPSTRUCTW,
    };

    let clean = crate::core::path_utils::strip_extended_prefix(path.trim()).replace('/', "\\");
    let trimmed = clean.trim_end_matches('\\');
    if trimmed.is_empty() || parent_dir(trimmed).is_none() {
        return Err("Root paths cannot be moved to the Recycle Bin.".to_string());
    }
    if trimmed.starts_with("\\\\") {
        return Err(
            "Network/UNC paths do not support the Windows Recycle Bin; uncheck Recycle Bin for permanent deletion."
                .to_string(),
        );
    }

    // SHFileOperationW requires a double-NUL-terminated UTF-16 path list.
    let mut wide: Vec<u16> = trimmed.encode_utf16().collect();
    wide.push(0);
    wide.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: windows::Win32::Foundation::HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR::from_raw(wide.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        fAnyOperationsAborted: windows::Win32::Foundation::BOOL(0),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    // SAFETY: `wide` is valid and double-NUL terminated for the full duration of SHFileOperationW.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!(
            "Failed to move '{}' to Recycle Bin (shell error 0x{:X})",
            trimmed, rc
        ));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err(format!("Recycle Bin operation aborted for '{}'", trimmed));
    }
    Ok(())
}

/// Splits `current_path` into clickable `(display_label, navigation_path)` breadcrumb segments.
pub fn breadcrumb_segments(
    source_label: &str,
    current_path: &str,
    is_remote: bool,
) -> Vec<(String, String)> {
    let trimmed = current_path.trim();
    if is_remote {
        let root_label = if source_label.trim().is_empty() {
            "/".to_string()
        } else {
            source_label.trim().to_string()
        };
        let mut out = vec![(root_label, "/".to_string())];
        let mut accum = String::new();
        for seg in trimmed.replace('\\', "/").split('/').filter(|s| !s.is_empty()) {
            accum.push('/');
            accum.push_str(seg);
            out.push((seg.to_string(), accum.clone()));
        }
        return out;
    }

    if trimmed.starts_with("\\\\") {
        let parts: Vec<&str> = trimmed
            .trim_start_matches('\\')
            .trim_end_matches('\\')
            .split('\\')
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() >= 2 {
            let root = format!("\\\\{}\\{}", parts[0], parts[1]);
            let mut out = vec![(root.clone(), root.clone())];
            let mut accum = root;
            for seg in &parts[2..] {
                accum = join_local_path(&accum, seg);
                out.push(((*seg).to_string(), accum.clone()));
            }
            return out;
        }
        if parts.len() == 1 {
            let root = format!("\\\\{}", parts[0]);
            return vec![(root.clone(), root)];
        }
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let drive = format!("{}:", (bytes[0] as char).to_ascii_uppercase());
        let root = format!("{}\\", drive);
        let mut out = vec![(drive, root.clone())];
        let rest = trimmed[2..].trim_matches(['\\', '/']);
        let mut accum = root;
        for seg in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
            accum = join_local_path(&accum, seg);
            out.push((seg.to_string(), accum.clone()));
        }
        return out;
    }

    if trimmed.is_empty() {
        Vec::new()
    } else {
        vec![(trimmed.to_string(), trimmed.to_string())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_temp_dir_sorted_and_respects_limit() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!("supercopy-browser-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("zeta_dir")).unwrap();
        std::fs::create_dir_all(base.join("Alpha_dir")).unwrap();
        std::fs::write(base.join("b.txt"), b"hello").unwrap();
        std::fs::write(base.join("a.txt"), b"hi").unwrap();

        let (entries, truncated) = list_local_dir(&base.to_string_lossy(), 100).unwrap();
        assert!(!truncated);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha_dir", "zeta_dir", "a.txt", "b.txt"]);
        assert!(entries[0].is_dir);
        assert_eq!(entries[2].size, 2);

        let (capped, truncated2) = list_local_dir(&base.to_string_lossy(), 2).unwrap();
        assert!(truncated2);
        assert_eq!(capped.len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn nonexistent_dir_returns_error() {
        let err = list_local_dir("C:\\definitely_missing_supercopy_dir_12345", 100).unwrap_err();
        assert!(err.contains("Failed to read"));
    }

    #[test]
    fn parent_dir_stops_at_roots() {
        assert_eq!(parent_dir("C:\\"), None);
        assert_eq!(parent_dir("C:\\Users\\Alice"), Some("C:\\Users".to_string()));
        assert_eq!(parent_dir("C:\\Users"), Some("C:\\".to_string()));
        assert_eq!(parent_dir("\\\\server\\share"), None);
        assert_eq!(
            parent_dir("\\\\server\\share\\folder\\sub"),
            Some("\\\\server\\share\\folder".to_string())
        );
        assert_eq!(
            parent_dir("\\\\server\\share\\folder"),
            Some("\\\\server\\share".to_string())
        );
    }

    #[test]
    fn unix_timestamp_and_local_formatting_work() {
        let ts = unix_secs_from_ymd_hms(2024, 1, 1, 12, 30, 45).unwrap();
        assert_eq!(ts, 1_704_112_245);
        assert!(unix_secs_from_ymd_hms(2024, 2, 30, 0, 0, 0).is_none());
        assert!(unix_secs_from_ymd_hms(2024, 13, 1, 0, 0, 0).is_none());
        let formatted = format_unix_local(ts);
        assert_eq!(formatted.len(), 16);
        assert_eq!(&formatted[4..5], "-");
        assert_eq!(&formatted[7..8], "-");
        assert_eq!(&formatted[10..11], " ");
        assert_eq!(&formatted[13..14], ":");
        assert_eq!(format_unix_local(0), "");
    }

    #[test]
    fn local_file_ops_and_breadcrumbs_work() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!("supercopy-browser-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base_str = base.to_string_lossy().into_owned();

        let created = create_local_dir(&base_str, "SubFolder").unwrap();
        assert!(std::path::Path::new(&created).is_dir());

        let renamed = rename_local_entry(&created, "RenamedFolder").unwrap();
        assert!(std::path::Path::new(&renamed).is_dir());
        assert!(!std::path::Path::new(&created).exists());

        let file_path = join_local_path(&renamed, "note.txt");
        std::fs::write(&file_path, b"abc").unwrap();
        delete_local_entry(&file_path, false).unwrap();
        assert!(!std::path::Path::new(&file_path).exists());

        delete_local_entry(&renamed, true).unwrap();
        assert!(!std::path::Path::new(&renamed).exists());
        assert!(create_local_dir(&base_str, "bad/name").is_err());

        let local_crumbs = breadcrumb_segments("C:", "C:\\Users\\Alice", false);
        assert_eq!(
            local_crumbs,
            vec![
                ("C:".to_string(), "C:\\".to_string()),
                ("Users".to_string(), "C:\\Users".to_string()),
                ("Alice".to_string(), "C:\\Users\\Alice".to_string()),
            ]
        );
        let unc_crumbs = breadcrumb_segments("", "\\\\nas\\share\\media\\4k", false);
        assert_eq!(
            unc_crumbs,
            vec![
                ("\\\\nas\\share".to_string(), "\\\\nas\\share".to_string()),
                ("media".to_string(), "\\\\nas\\share\\media".to_string()),
                ("4k".to_string(), "\\\\nas\\share\\media\\4k".to_string()),
            ]
        );
        let remote_crumbs = breadcrumb_segments("mango", "/web_video/anime", true);
        assert_eq!(
            remote_crumbs,
            vec![
                ("mango".to_string(), "/".to_string()),
                ("web_video".to_string(), "/web_video".to_string()),
                ("anime".to_string(), "/web_video/anime".to_string()),
            ]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hidden_and_system_entry_detection_works() {
        assert!(is_hidden_name(".Encrypted"));
        assert!(is_hidden_name(".shortcut-targets-by-id"));
        assert!(is_hidden_name("#recycle"));
        assert!(is_hidden_name("#RECYCLE"));
        assert!(!is_hidden_name("Documents"));
        assert!(!is_hidden_name("report.pdf"));

        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!("supercopy-browser-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let vis_file = base.join("visible.txt");
        let dot_file = base.join(".hidden_dot");
        let win_hidden = base.join("win_hidden.txt");
        std::fs::write(&vis_file, b"ok").unwrap();
        std::fs::write(&dot_file, b"ok").unwrap();
        std::fs::write(&win_hidden, b"ok").unwrap();

        #[cfg(windows)]
        {
            use windows::core::PCWSTR;
            use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
            let mut wide: Vec<u16> = win_hidden.to_string_lossy().encode_utf16().collect();
            wide.push(0);
            unsafe {
                let _ = SetFileAttributesW(PCWSTR::from_raw(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN);
            }
        }

        let (entries, _) = list_local_dir(&base.to_string_lossy(), 100).unwrap();
        let vis = entries.iter().find(|e| e.name == "visible.txt").unwrap();
        let dot = entries.iter().find(|e| e.name == ".hidden_dot").unwrap();
        let hidden = entries.iter().find(|e| e.name == "win_hidden.txt").unwrap();
        assert!(!vis.is_hidden);
        assert!(dot.is_hidden);
        #[cfg(windows)]
        assert!(hidden.is_hidden);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn recycle_local_entry_rejects_drive_roots_and_unc_paths() {
        assert!(recycle_local_entry("C:\\").is_err());
        assert!(recycle_local_entry("D:/").is_err());
        assert!(recycle_local_entry("").is_err());
        let unc_err = recycle_local_entry("\\\\server\\share\\file.txt").unwrap_err();
        assert!(unc_err.to_ascii_lowercase().contains("unc") || unc_err.to_ascii_lowercase().contains("network"));
    }
}
