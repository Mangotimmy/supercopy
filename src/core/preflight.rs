//! Pre-flight health check: illegal/reserved filenames, path length limits, destination free
//! space, volume SMART status, and one-click filename sanitizer (Feature #19).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::core::path_utils::{to_extended_path, to_wide};
use crate::platform::disk_space::{check_disk_space_sufficiency, get_available_free_space};

/// Severity of a pre-flight finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightSeverity {
    Warning,
    Error,
}

/// Category of a pre-flight finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightKind {
    IllegalCharacters,
    ReservedDeviceName,
    TrailingDotOrSpace,
    PathExceedsMaxPath,
    PathExceedsNtLimit,
    InsufficientDiskSpace,
    SmartPredictFailure,
    SourceMissing,
    /// Two distinct source files map to the same case-insensitive Windows destination path
    /// (e.g. `File.txt` vs `file.txt` from WSL2/ext4/SFTP/NFS).
    CaseCollision,
}

/// One issue discovered during pre-flight inspection.
#[derive(Debug, Clone)]
pub struct PreflightIssue {
    pub severity: PreflightSeverity,
    pub kind: PreflightKind,
    pub path: String,
    pub message: String,
    /// Suggested sanitized filename/path when auto-fixable.
    pub suggested_fix: Option<String>,
}

/// Aggregate result of [`run_preflight_check`].
#[derive(Debug, Clone, Default)]
pub struct PreflightReport {
    pub scanned_files: u64,
    pub total_source_bytes: u64,
    pub available_dest_bytes: u64,
    pub smart_checked: bool,
    pub smart_predict_failure: bool,
    pub issues: Vec<PreflightIssue>,
}

impl PreflightReport {
    /// Returns `true` if any issue has `PreflightSeverity::Error`.
    pub fn has_blockers(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == PreflightSeverity::Error)
    }

    /// Formats a human-readable summary suitable for CLI or dialog display.
    pub fn format_summary(&self) -> String {
        let errors = self
            .issues
            .iter()
            .filter(|i| i.severity == PreflightSeverity::Error)
            .count();
        let warnings = self
            .issues
            .iter()
            .filter(|i| i.severity == PreflightSeverity::Warning)
            .count();
        let mut out = format!(
            "Pre-flight check: {} file(s), {} bytes required, {} bytes free | {} error(s), {} warning(s)\n",
            self.scanned_files,
            self.total_source_bytes,
            self.available_dest_bytes,
            errors,
            warnings
        );
        for issue in &self.issues {
            let tag = match issue.severity {
                PreflightSeverity::Error => "ERROR",
                PreflightSeverity::Warning => "WARN ",
            };
            out.push_str(&format!("[{tag}] {}: {}", issue.path, issue.message));
            if let Some(fix) = &issue.suggested_fix {
                out.push_str(&format!(" (fix: {fix})"));
            }
            out.push('\n');
        }
        out
    }
}

const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "CONIN$", "CONOUT$", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_illegal_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32
}

/// Checks a single filename component (not a full path) for Windows naming problems.
pub fn validate_filename(name: &str) -> Vec<PreflightKind> {
    let mut problems = Vec::new();
    if name.chars().any(is_illegal_char) {
        problems.push(PreflightKind::IllegalCharacters);
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    if RESERVED_NAMES.contains(&stem.as_str()) {
        problems.push(PreflightKind::ReservedDeviceName);
    }
    if name.ends_with('.') || name.ends_with(' ') {
        problems.push(PreflightKind::TrailingDotOrSpace);
    }
    problems
}

/// One-click sanitizer that turns any invalid Windows filename into a valid, safe filename.
pub fn auto_fix_filename(name: &str) -> String {
    let mut fixed: String = name
        .chars()
        .map(|c| if is_illegal_char(c) { '_' } else { c })
        .collect();
    while fixed.ends_with('.') || fixed.ends_with(' ') {
        fixed.pop();
    }
    if fixed.is_empty() {
        fixed = "_unnamed".to_string();
    }
    let stem = fixed
        .split('.')
        .next()
        .unwrap_or(&fixed)
        .to_ascii_uppercase();
    if RESERVED_NAMES.contains(&stem.as_str()) {
        fixed = format!("_{fixed}");
    }
    fixed
}

/// Queries SMART failure prediction on the volume backing `dest_dir` via
/// `IOCTL_STORAGE_PREDICT_FAILURE` (0x002D1100). Returns `Some(true)` if the drive reports an
/// imminent failure, `Some(false)` if healthy, or `None` if SMART is unavailable (e.g. virtual
/// disk or non-elevated session).
pub fn query_volume_smart_predict_failure(dest_dir: &Path) -> Option<bool> {
    let s = dest_dir.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let drive_letter = bytes[0] as char;
    let vol_path = format!(r"\\.\{drive_letter}:");
    let wide = to_wide(&vol_path);
    // SAFETY: NUL-terminated wide path, closed immediately below.
    let handle = unsafe {
        CreateFileW(
            PCWSTR::from_raw(wide.as_ptr()),
            0, // metadata-only access (no read/write required)
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;

    const IOCTL_STORAGE_PREDICT_FAILURE: u32 = 0x002D_1100;
    #[repr(C)]
    struct StoragePredictFailure {
        predict_failure: u32,
        vendor_specific: [u8; 512],
    }
    let mut out = StoragePredictFailure {
        predict_failure: 0,
        vendor_specific: [0u8; 512],
    };
    let mut returned = 0u32;
    // SAFETY: `handle` is valid, `out` is sized to match STORAGE_PREDICT_FAILURE.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_PREDICT_FAILURE,
            None,
            0,
            Some(&mut out as *mut _ as *mut core::ffi::c_void),
            std::mem::size_of::<StoragePredictFailure>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    // SAFETY: closing our own handle.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok {
        Some(out.predict_failure != 0)
    } else {
        None
    }
}

/// Detects case-insensitive Windows path collisions among projected destination paths
/// (e.g. `dir\File.txt` and `dir\file.txt` originating from case-sensitive WSL2/ext4/SFTP/NFS).
pub fn detect_case_collisions(paths: &[String]) -> Vec<PreflightIssue> {
    let mut seen: HashMap<String, (String, usize)> = HashMap::with_capacity(paths.len());
    let mut issues = Vec::new();
    for path in paths {
        let key = path.to_uppercase();
        match seen.get_mut(&key) {
            Some((first, count)) => {
                if first != path {
                    *count += 1;
                    let idx = *count;
                    let p = Path::new(path);
                    let suggested = match (
                        p.file_stem().and_then(|s| s.to_str()),
                        p.extension().and_then(|e| e.to_str()),
                    ) {
                        (Some(stem), Some(ext)) => format!("{stem} (conflict {idx}).{ext}"),
                        (Some(stem), None) => format!("{stem} (conflict {idx})"),
                        _ => format!("conflict_{idx}"),
                    };
                    issues.push(PreflightIssue {
                        severity: PreflightSeverity::Error,
                        kind: PreflightKind::CaseCollision,
                        path: path.clone(),
                        message: format!(
                            "Case-insensitive collision with '{first}' on Windows destination"
                        ),
                        suggested_fix: Some(suggested),
                    });
                }
            }
            None => {
                seen.insert(key, (path.clone(), 1));
            }
        }
    }
    issues
}

/// Runs a full pre-flight health check for copying `sources` into `dest_dir`.
pub fn run_preflight_check(sources: &[PathBuf], dest_dir: &Path) -> PreflightReport {
    let mut report = PreflightReport::default();
    let mut projected_paths: Vec<String> = Vec::new();

    for src in sources {
        if !src.exists() {
            report.issues.push(PreflightIssue {
                severity: PreflightSeverity::Error,
                kind: PreflightKind::SourceMissing,
                path: src.to_string_lossy().into_owned(),
                message: "Source path does not exist".to_string(),
                suggested_fix: None,
            });
            continue;
        }
        inspect_path_recursive(src, src, dest_dir, &mut report, &mut projected_paths);
    }

    report
        .issues
        .extend(detect_case_collisions(&projected_paths));

    // Free space check.
    let dest_str = dest_dir.to_string_lossy();
    report.available_dest_bytes = get_available_free_space(&dest_str).unwrap_or(0);
    if let Err((avail, required)) = check_disk_space_sufficiency(&dest_str, report.total_source_bytes)
    {
        report.available_dest_bytes = avail;
        report.issues.push(PreflightIssue {
            severity: PreflightSeverity::Error,
            kind: PreflightKind::InsufficientDiskSpace,
            path: dest_str.into_owned(),
            message: format!(
                "Insufficient free space: need {required} bytes, only {avail} bytes available"
            ),
            suggested_fix: None,
        });
    }

    // SMART drive health check.
    if let Some(failing) = query_volume_smart_predict_failure(dest_dir) {
        report.smart_checked = true;
        report.smart_predict_failure = failing;
        if failing {
            report.issues.push(PreflightIssue {
                severity: PreflightSeverity::Warning,
                kind: PreflightKind::SmartPredictFailure,
                path: dest_dir.to_string_lossy().into_owned(),
                message: "Destination drive SMART reports predicted hardware failure".to_string(),
                suggested_fix: None,
            });
        }
    }

    report
}

fn inspect_path_recursive(
    root: &Path,
    cur: &Path,
    dest_dir: &Path,
    report: &mut PreflightReport,
    projected_paths: &mut Vec<String>,
) {
    let rel = cur.strip_prefix(root).unwrap_or(cur);
    let projected = if rel.as_os_str().is_empty() {
        match cur.file_name() {
            Some(n) => dest_dir.join(n),
            None => dest_dir.to_path_buf(),
        }
    } else if let Some(root_name) = root.file_name() {
        dest_dir.join(root_name).join(rel)
    } else {
        dest_dir.join(rel)
    };
    projected_paths.push(projected.to_string_lossy().into_owned());

    if let Some(fname) = cur.file_name().and_then(|n| n.to_str()) {
        let problems = validate_filename(fname);
        if !problems.is_empty() {
            let fix = auto_fix_filename(fname);
            for kind in problems {
                report.issues.push(PreflightIssue {
                    severity: PreflightSeverity::Error,
                    kind,
                    path: cur.to_string_lossy().into_owned(),
                    message: format!("Invalid Windows filename '{fname}'"),
                    suggested_fix: Some(fix.clone()),
                });
            }
        }
    }

    let proj_utf16_len = projected.to_string_lossy().encode_utf16().count();
    if proj_utf16_len > 32_767 {
        report.issues.push(PreflightIssue {
            severity: PreflightSeverity::Error,
            kind: PreflightKind::PathExceedsNtLimit,
            path: projected.to_string_lossy().into_owned(),
            message: format!("Destination path length ({proj_utf16_len}) exceeds 32,767 UTF-16 limit"),
            suggested_fix: None,
        });
    } else if proj_utf16_len >= 260 {
        report.issues.push(PreflightIssue {
            severity: PreflightSeverity::Warning,
            kind: PreflightKind::PathExceedsMaxPath,
            path: projected.to_string_lossy().into_owned(),
            message: format!("Destination path length ({proj_utf16_len}) exceeds legacy MAX_PATH (260); extended-path prefix will be used"),
            suggested_fix: None,
        });
    }

    let ext = to_extended_path(&cur.to_string_lossy());
    if let Ok(meta) = fs::metadata(&ext) {
        if meta.is_file() {
            report.scanned_files += 1;
            report.total_source_bytes = report.total_source_bytes.saturating_add(meta.len());
        } else if meta.is_dir() && !meta.file_type().is_symlink() {
            if let Ok(rd) = fs::read_dir(&ext) {
                for entry in rd.flatten() {
                    inspect_path_recursive(
                        root,
                        &cur.join(entry.file_name()),
                        dest_dir,
                        report,
                        projected_paths,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_case_collisions_flags_ext4_style_case_duplicates() {
        let paths = vec![
            r"D:\out\README.md".to_string(),
            r"D:\out\readme.md".to_string(),
            r"D:\out\unique.txt".to_string(),
            r"D:\out\Sub\File.bin".to_string(),
            r"D:\out\sub\FILE.BIN".to_string(),
        ];
        let issues = detect_case_collisions(&paths);
        assert_eq!(issues.len(), 2);
        assert!(issues.iter().all(|i| i.kind == PreflightKind::CaseCollision));
        assert!(issues.iter().all(|i| i.severity == PreflightSeverity::Error));
        assert_eq!(
            issues[0].suggested_fix.as_deref(),
            Some("readme (conflict 2).md")
        );
        assert_eq!(
            issues[1].suggested_fix.as_deref(),
            Some("FILE (conflict 2).BIN")
        );
    }

    #[test]
    fn detect_case_collisions_ignores_identical_or_distinct_paths() {
        let paths = vec![
            r"D:\out\alpha.txt".to_string(),
            r"D:\out\alpha.txt".to_string(),
            r"D:\out\beta.txt".to_string(),
        ];
        assert!(detect_case_collisions(&paths).is_empty());
    }
}
