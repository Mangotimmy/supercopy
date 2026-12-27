//! UI-free user-input validation and friendly Windows OS error translation.
//!
//! Guards transfer destinations, settings fields, job definitions, and user-initiated file
//! operations against common user mistakes (copying a folder into itself, illegal Windows
//! path characters, invalid hex colors / dates / hotspot passwords, reserved device names).

use std::path::Path;

use crate::core::path_utils;
use crate::core::types::TransferMode;

/// Structured validation failure returned to the UI with a localized i18n key and detail argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserValidationError {
    pub i18n_key: &'static str,
    pub detail: String,
}

impl UserValidationError {
    pub fn new(i18n_key: &'static str, detail: impl Into<String>) -> Self {
        Self {
            i18n_key,
            detail: detail.into(),
        }
    }
}

const RESERVED_WIN_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Returns `true` if any path segment in `path` contains illegal Windows characters or reserved names.
pub fn find_illegal_windows_path_segment(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip drive prefix (`C:\`) or UNC prefix (`\\server\share\`) before checking segments.
    let rest = if let Some(after_unc) = trimmed.strip_prefix(r"\\") {
        let mut parts = after_unc.splitn(3, '\\');
        let _server = parts.next();
        let _share = parts.next();
        parts.next().unwrap_or("")
    } else if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        trimmed[2..].trim_start_matches(['\\', '/'])
    } else {
        trimmed
    };

    for seg in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
        if seg.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | ':') || (c as u32) < 32) {
            return Some(seg.to_string());
        }
        let stem = seg.split('.').next().unwrap_or(seg).trim_end();
        if RESERVED_WIN_NAMES
            .iter()
            .any(|r| r.eq_ignore_ascii_case(stem))
        {
            return Some(seg.to_string());
        }
    }
    None
}

fn canonical_compare_key(path: &str) -> String {
    let norm = path_utils::normalize_path(path, false);
    norm.trim_end_matches(['\\', '/']).to_ascii_lowercase()
}

/// Returns `true` when `dest` is identical to `src` or inside `src` (self-nesting hazard).
pub fn is_same_or_descendant_path(src: &str, dest: &str) -> bool {
    let s = canonical_compare_key(src);
    let d = canonical_compare_key(dest);
    if s.is_empty() || d.is_empty() {
        return false;
    }
    if s == d {
        return true;
    }
    let prefix = format!("{s}\\");
    d.starts_with(&prefix)
}

/// Validates user-supplied transfer `sources`, `destination`, and `mode` before starting or queueing.
pub fn validate_transfer_paths(
    sources: &[String],
    destination: &str,
    mode: TransferMode,
    check_filesystem: bool,
) -> Result<(), UserValidationError> {
    if sources.is_empty() {
        let key = if mode.is_delete() {
            "transfer.err.no_delete_items"
        } else if mode.is_verify() {
            "transfer.err.no_verify_items"
        } else {
            "transfer.err.no_items"
        };
        return Err(UserValidationError::new(key, ""));
    }
    if mode.is_delete() {
        return Ok(());
    }
    let dest = destination.trim();
    if dest.is_empty() {
        if mode.is_verify() {
            return Ok(());
        }
        return Err(UserValidationError::new("transfer.err.dest_required", ""));
    }
    if path_utils::is_remote_url(dest) {
        return Ok(());
    }
    if let Some(bad) = find_illegal_windows_path_segment(dest) {
        return Err(UserValidationError::new("transfer.err.dest_illegal_chars", bad));
    }
    if check_filesystem && path_utils::file_exists(dest) {
        return Err(UserValidationError::new("transfer.err.dest_is_file", dest));
    }

    // Guard against copying/moving a folder into itself or its own subdirectory.
    if !mode.is_verify() {
        for src in sources {
            let src_t = src.trim();
            if src_t.is_empty() || path_utils::is_remote_url(src_t) {
                continue;
            }
            let src_is_dir = if check_filesystem {
                Path::new(src_t).is_dir()
            } else {
                src_t.ends_with('\\') || src_t.ends_with('/') || is_same_or_descendant_path(src_t, dest)
            };
            if src_is_dir && is_same_or_descendant_path(src_t, dest) {
                return Err(UserValidationError::new(
                    "transfer.err.dest_inside_source",
                    format!("{src_t} -> {dest}"),
                ));
            }
            if mode.is_move() {
                let parent = path_utils::get_parent_directory(src_t);
                if !parent.is_empty() && canonical_compare_key(&parent) == canonical_compare_key(dest) {
                    return Err(UserValidationError::new(
                        "transfer.err.move_same_folder",
                        dest,
                    ));
                }
            }
        }
    }

    Ok(())
}

/// Validates and normalizes a `#RRGGBB` hex color input (auto-prepending `#` for 6-digit hex).
pub fn validate_hex_color_input(raw: &str) -> Result<String, UserValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let with_hash = if trimmed.starts_with('#') {
        trimmed.to_ascii_uppercase()
    } else if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{}", trimmed.to_ascii_uppercase())
    } else {
        trimmed.to_ascii_uppercase()
    };
    if with_hash.len() == 7
        && with_hash.starts_with('#')
        && with_hash[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        Ok(with_hash)
    } else {
        Err(UserValidationError::new("validation.err.invalid_hex", trimmed))
    }
}

/// Validates an optional `YYYY-MM-DD` date filter input.
pub fn validate_iso_date_input(raw: &str) -> Result<String, UserValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err(UserValidationError::new("validation.err.invalid_date", trimmed));
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        parts[0].parse::<i32>(),
        parts[1].parse::<u32>(),
        parts[2].parse::<u32>(),
    ) else {
        return Err(UserValidationError::new("validation.err.invalid_date", trimmed));
    };
    if crate::core::browser::unix_secs_from_ymd_hms(y, m, d, 0, 0, 0).is_none() {
        return Err(UserValidationError::new("validation.err.invalid_date", trimmed));
    }
    Ok(trimmed.to_string())
}

/// Validates a Job Manager definition before saving or scheduling.
pub fn validate_job_input(
    name: &str,
    source: &str,
    dest: &str,
    schedule: &str,
) -> Result<(), UserValidationError> {
    let n = name.trim();
    if n.is_empty() || source.trim().is_empty() || dest.trim().is_empty() {
        return Err(UserValidationError::new("job.err.required_fields", ""));
    }
    if n.chars()
        .any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(UserValidationError::new("validation.err.job_name_chars", n));
    }
    let sched = schedule.trim();
    if !sched.is_empty() {
        let mut parts = sched.split(':');
        let ok = match (parts.next(), parts.next(), parts.next()) {
            (Some(h), Some(m), None) => match (h.parse::<u32>(), m.parse::<u32>()) {
                (Ok(hh), Ok(mm)) => hh < 24 && mm < 60,
                _ => false,
            },
            _ => false,
        };
        if !ok {
            return Err(UserValidationError::new("validation.err.invalid_time", sched));
        }
    }
    Ok(())
}

/// Maps common Windows `os error N` codes to an actionable localized i18n key.
pub fn classify_friendly_os_error(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("os error 32")
        || lower.contains("os error 33")
        || lower.contains("being used by another process")
    {
        Some("os.err.file_in_use")
    } else if lower.contains("os error 5)") || lower.contains("os error 5 ") || lower.ends_with("os error 5") || lower.contains("access is denied") {
        Some("os.err.access_denied")
    } else if lower.contains("os error 112") || lower.contains("not enough space") {
        Some("os.err.disk_full")
    } else if lower.contains("os error 123") || lower.contains("syntax is incorrect") {
        Some("os.err.invalid_name")
    } else if lower.contains("os error 206") || lower.contains("filename or extension is too long") {
        Some("os.err.path_too_long")
    } else if lower.contains("os error 2)")
        || lower.contains("os error 3)")
        || lower.contains("os error 21)")
        || lower.contains("cannot find the path")
        || lower.contains("cannot find the file")
    {
        Some("os.err.not_found")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_self_nested_and_illegal_transfer_destinations() {
        let err = validate_transfer_paths(
            &[r"C:\Projects\App".to_string()],
            r"C:\Projects\App\Backup",
            TransferMode::CopyOverwrite,
            false,
        )
        .unwrap_err();
        assert_eq!(err.i18n_key, "transfer.err.dest_inside_source");

        let bad_char = validate_transfer_paths(
            &[r"C:\file.txt".to_string()],
            r"D:\Back*up\Out",
            TransferMode::CopyOverwrite,
            false,
        )
        .unwrap_err();
        assert_eq!(bad_char.i18n_key, "transfer.err.dest_illegal_chars");

        let reserved = validate_transfer_paths(
            &[r"C:\file.txt".to_string()],
            r"D:\CON\Out",
            TransferMode::CopyOverwrite,
            false,
        )
        .unwrap_err();
        assert_eq!(reserved.i18n_key, "transfer.err.dest_illegal_chars");

        let same_move = validate_transfer_paths(
            &[r"C:\Data\a.txt".to_string()],
            r"C:\Data",
            TransferMode::MoveOverwrite,
            false,
        )
        .unwrap_err();
        assert_eq!(same_move.i18n_key, "transfer.err.move_same_folder");

        assert!(validate_transfer_paths(
            &[r"C:\Projects\App".to_string()],
            r"D:\Backups\App",
            TransferMode::CopyOverwrite,
            false,
        )
        .is_ok());
    }

    #[test]
    fn validates_hex_colors_dates_and_jobs() {
        assert_eq!(validate_hex_color_input("ff8800").unwrap(), "#FF8800");
        assert!(validate_hex_color_input("#GGGGGG").is_err());

        assert_eq!(validate_iso_date_input("2026-12-27").unwrap(), "2026-12-27");
        assert!(validate_iso_date_input("2026-02-31").is_err());
        assert!(validate_iso_date_input("12/27/2026").is_err());

        assert!(validate_job_input("Nightly", r"C:\A", r"D:\B", "23:45").is_ok());
        assert!(validate_job_input("Bad/Name", r"C:\A", r"D:\B", "02:00").is_err());
        assert!(validate_job_input("Nightly", r"C:\A", r"D:\B", "25:99").is_err());
    }

    #[test]
    fn maps_common_windows_os_errors() {
        assert_eq!(
            classify_friendly_os_error("Failed: The process cannot access the file (os error 32)"),
            Some("os.err.file_in_use")
        );
        assert_eq!(
            classify_friendly_os_error("Access is denied. (os error 5)"),
            Some("os.err.access_denied")
        );
        assert_eq!(
            classify_friendly_os_error("There is not enough space on the disk. (os error 112)"),
            Some("os.err.disk_full")
        );
    }
}
