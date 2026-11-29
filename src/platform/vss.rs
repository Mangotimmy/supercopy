//! Volume Shadow Copy Service (VSS) snapshot source for copying locked/in-use files (Feature #9).
//!
//! Provides:
//! - Locked-file Win32 error detection (`ERROR_SHARING_VIOLATION` = 32, `ERROR_LOCK_VIOLATION` = 33)
//! - Safe drive-letter validation and shadow-path mapping (`C:\db\app.sqlite` ->
//!   `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN\db\app.sqlite`)
//! - RAII [`VssSnapshotGuard`] that creates a shadow copy via `Win32_ShadowCopy` CIM (requires
//!   elevation) and automatically deletes the shadow copy on `Drop`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ERROR_SHARING_VIOLATION: u32 = 32;
const ERROR_LOCK_VIOLATION: u32 = 33;

/// Returns `true` if a Win32 error code indicates a locked/in-use source file that VSS can bypass.
pub fn is_locked_file_error(win32_error: u32) -> bool {
    win32_error == ERROR_SHARING_VIOLATION || win32_error == ERROR_LOCK_VIOLATION
}

/// Validates and extracts an uppercase drive root like `"C:\\"` from `path`.
pub fn extract_drive_root(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = trimmed.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(format!("{}:\\", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

/// Maps a local path (`C:\folder\file.pst`) onto a VSS shadow device object
/// (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy7\folder\file.pst`).
pub fn map_path_to_shadow(original_path: &Path, shadow_device_object: &str) -> Result<PathBuf, String> {
    let s = original_path.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = trimmed.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return Err(format!(
            "cannot map non-drive path '{}' onto VSS shadow copy",
            original_path.display()
        ));
    }
    let rel = trimmed[2..].trim_start_matches(['\\', '/']);
    let dev = shadow_device_object.trim_end_matches(['\\', '/']);
    let full = if rel.is_empty() {
        format!("{dev}\\")
    } else {
        format!("{dev}\\{rel}")
    };
    Ok(PathBuf::from(full))
}

/// An active Volume Shadow Copy that is automatically deleted when dropped.
#[derive(Debug)]
pub struct VssSnapshotGuard {
    /// Shadow copy GUID (`{...}`).
    pub shadow_id: String,
    /// NT device object path (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`).
    pub device_object: String,
    /// Volume root (`C:\`).
    pub volume_root: String,
}

impl VssSnapshotGuard {
    /// Creates a new VSS snapshot for the volume containing `path` using PowerShell CIM
    /// (`Win32_ShadowCopy::Create`). Requires administrator privileges.
    pub fn create_for_path(path: &Path) -> Result<Self, String> {
        let volume_root = extract_drive_root(path)
            .ok_or_else(|| format!("VSS requires a local drive path, got '{}'", path.display()))?;
        // Strict validation: `volume_root` is guaranteed to be `[A-Z]:\` (3 chars), zero injection risk.
        let script = format!(
            "$r = (Get-CimClass -Namespace root/cimv2 -ClassName Win32_ShadowCopy) | Out-Null; \
             $res = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{Volume='{volume_root}';Context='ClientAccessible'}}; \
             if ($res.ReturnValue -ne 0) {{ Write-Error \"VSS Create failed: $($res.ReturnValue)\"; exit 1 }}; \
             $sc = Get-CimInstance Win32_ShadowCopy -Filter \"ID='$($res.ShadowID)'\"; \
             Write-Output \"$($res.ShadowID)|$($sc.DeviceObject)\""
        );
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("failed to launch powershell for VSS: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "VSS snapshot creation failed (administrator privileges required): {}",
                stderr.trim()
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let line = stdout.lines().last().unwrap_or("").trim();
        let Some((id, dev)) = line.split_once('|') else {
            return Err(format!("unexpected VSS output: {line}"));
        };
        if id.is_empty() || dev.is_empty() {
            return Err("VSS returned empty shadow ID or device object".to_string());
        }
        Ok(Self {
            shadow_id: id.to_string(),
            device_object: dev.to_string(),
            volume_root,
        })
    }

    /// Maps `original_path` onto this snapshot's shadow device.
    pub fn shadow_path(&self, original_path: &Path) -> Result<PathBuf, String> {
        map_path_to_shadow(original_path, &self.device_object)
    }
}

impl Drop for VssSnapshotGuard {
    fn drop(&mut self) {
        // Validate GUID characters strictly (`{`, `}`, hex digits, `-`) before deleting.
        if self.shadow_id.is_empty()
            || !self
                .shadow_id
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, '{' | '}' | '-'))
        {
            return;
        }
        let script = format!(
            "Get-CimInstance Win32_ShadowCopy -Filter \"ID='{}'\" | Remove-CimInstance",
            self.shadow_id
        );
        let _ = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}
