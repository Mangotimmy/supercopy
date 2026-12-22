//! Volume Shadow Copy Service (VSS) snapshot source for copying locked/in-use files (Feature #9).
//!
//! Provides:
//! - Locked-file Win32 error detection (`ERROR_SHARING_VIOLATION` = 32, `ERROR_LOCK_VIOLATION` = 33)
//! - Safe drive-letter validation and shadow-path mapping (`C:\db\app.sqlite` ->
//!   `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN\db\app.sqlite`)
//! - RAII [`VssSnapshotGuard`] that creates a shadow copy via `Win32_ShadowCopy` CIM (requires
//!   elevation) and automatically deletes the shadow copy on `Drop`.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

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

/// Job-scoped Volume Shadow Copy cache that creates at most one snapshot per volume per run
/// and caches negative results (unprivileged / unsupported volume) so subsequent locked files
/// never re-spawn `powershell.exe`.
///
/// Calling [`Self::clear`] (or dropping the manager) releases all `Arc<VssSnapshotGuard>`
/// handles, which automatically deletes every shadow copy created during the job.
#[derive(Default)]
pub struct VssSnapshotManager {
    entries: Mutex<HashMap<String, Result<Arc<VssSnapshotGuard>, String>>>,
}

impl VssSnapshotManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves `original_path` onto a cached (or newly created) job-scoped VSS shadow copy.
    pub fn resolve_shadow_path(
        &self,
        original_path: &Path,
    ) -> Result<(Arc<VssSnapshotGuard>, PathBuf), String> {
        self.resolve_with_creator(original_path, VssSnapshotGuard::create_for_path)
    }

    /// Injectable variant of [`Self::resolve_shadow_path`] for deterministic testing.
    pub fn resolve_with_creator<F>(
        &self,
        original_path: &Path,
        creator: F,
    ) -> Result<(Arc<VssSnapshotGuard>, PathBuf), String>
    where
        F: FnOnce(&Path) -> Result<VssSnapshotGuard, String>,
    {
        let volume_root = extract_drive_root(original_path).ok_or_else(|| {
            format!(
                "VSS requires a local drive path, got '{}'",
                original_path.display()
            )
        })?;

        // Fast path: already created or negatively cached for this volume.
        {
            let guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.get(&volume_root) {
                return match cached {
                    Ok(snap) => {
                        let mapped = snap.shadow_path(original_path)?;
                        Ok((Arc::clone(snap), mapped))
                    }
                    Err(reason) => Err(reason.clone()),
                };
            }
        }

        // Slow path: serialize snapshot creation per volume under the manager lock so two
        // concurrent workers hitting locked files on `C:\` never create duplicate snapshots.
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = guard.get(&volume_root) {
            return match cached {
                Ok(snap) => {
                    let mapped = snap.shadow_path(original_path)?;
                    Ok((Arc::clone(snap), mapped))
                }
                Err(reason) => Err(reason.clone()),
            };
        }

        match creator(original_path) {
            Ok(snap) => {
                let arc = Arc::new(snap);
                let mapped = arc.shadow_path(original_path)?;
                guard.insert(volume_root, Ok(Arc::clone(&arc)));
                Ok((arc, mapped))
            }
            Err(err) => {
                guard.insert(volume_root, Err(err.clone()));
                Err(err)
            }
        }
    }

    /// Releases all cached shadow copies and negative-cache entries (typically at job end/reset).
    pub fn clear(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }
}

/// A readable file handle backed either by direct shared access, `FILE_FLAG_BACKUP_SEMANTICS`,
/// or an active RAII [`VssSnapshotGuard`] shadow copy for exclusively locked files.
pub struct LockedFileReader {
    pub file: File,
    /// Kept alive until the reader is dropped so the shadow device stays mounted.
    pub vss_guard: Option<VssSnapshotGuard>,
    pub used_vss: bool,
}

impl Read for LockedFileReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for LockedFileReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Opens `path` for reading with progressive lock-bypass fallback:
/// 1. Standard non-locking read (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`).
/// 2. On `ERROR_SHARING_VIOLATION` / `ERROR_LOCK_VIOLATION`, retries with
///    `FILE_FLAG_BACKUP_SEMANTICS`.
/// 3. If still exclusively locked (e.g. Excel / SQLite / running game), creates a temporary
///    VSS snapshot via [`VssSnapshotGuard`] and opens the shadow copy read-only.
pub fn open_file_with_lock_fallback(path: &Path) -> Result<LockedFileReader, String> {
    let share_all = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    match OpenOptions::new().read(true).share_mode(share_all).open(path) {
        Ok(file) => {
            return Ok(LockedFileReader {
                file,
                vss_guard: None,
                used_vss: false,
            });
        }
        Err(first_err) => {
            let code = first_err.raw_os_error().unwrap_or(0) as u32;
            if !is_locked_file_error(code) {
                return Err(format!("open {:?} failed: {first_err}", path));
            }
            // Tier 2: retry with FILE_FLAG_BACKUP_SEMANTICS
            if let Ok(file) = OpenOptions::new()
                .read(true)
                .share_mode(share_all)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(path)
            {
                return Ok(LockedFileReader {
                    file,
                    vss_guard: None,
                    used_vss: false,
                });
            }
            // Tier 3: Volume Shadow Copy snapshot fallback (requires elevation)
            let guard = VssSnapshotGuard::create_for_path(path)
                .map_err(|vss_err| format!("file {:?} is locked ({first_err}); {vss_err}", path))?;
            let shadow = guard.shadow_path(path)?;
            let file = OpenOptions::new()
                .read(true)
                .share_mode(share_all)
                .open(&shadow)
                .map_err(|e| format!("open VSS shadow {:?} failed: {e}", shadow))?;
            Ok(LockedFileReader {
                file,
                vss_guard: Some(guard),
                used_vss: true,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_file_with_lock_fallback_reads_regular_and_shared_files() {
        let path = std::env::temp_dir().join(format!("supercopy_vss_rw_{}.bin", std::process::id()));
        std::fs::write(&path, b"live-db-snapshot-bytes").unwrap();
        let mut reader = open_file_with_lock_fallback(&path).expect("open regular file");
        assert!(!reader.used_vss);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"live-db-snapshot-bytes");
        drop(reader);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lock_error_detection_and_shadow_mapping() {
        assert!(is_locked_file_error(32));
        assert!(is_locked_file_error(33));
        assert!(!is_locked_file_error(2));
        let mapped = map_path_to_shadow(
            Path::new(r"C:\Games\save.db"),
            r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy5",
        )
        .unwrap();
        assert_eq!(
            mapped,
            PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy5\Games\save.db")
        );
    }

    #[test]
    fn vss_manager_reuses_snapshot_per_volume_and_caches_negative_results() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mgr = VssSnapshotManager::new();
        let create_calls = AtomicUsize::new(0);

        // First locked file on C:\ creates one snapshot; second reuses it.
        let (g1, p1) = mgr
            .resolve_with_creator(Path::new(r"C:\app\db1.sqlite"), |_| {
                create_calls.fetch_add(1, Ordering::SeqCst);
                Ok(VssSnapshotGuard {
                    // Non-GUID mock ID so Drop does not invoke PowerShell.
                    shadow_id: "mock-snapshot-no-ps".to_string(),
                    device_object: r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy99".to_string(),
                    volume_root: r"C:\".to_string(),
                })
            })
            .expect("first resolve");
        let (g2, p2) = mgr
            .resolve_with_creator(Path::new(r"c:\app\db2.sqlite"), |_| {
                create_calls.fetch_add(1, Ordering::SeqCst);
                unreachable!("second file on same volume must reuse cached snapshot")
            })
            .expect("second resolve");

        assert_eq!(create_calls.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&g1, &g2));
        assert_eq!(
            p1,
            PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy99\app\db1.sqlite")
        );
        assert_eq!(
            p2,
            PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy99\app\db2.sqlite")
        );

        // Negative caching on D:\ prevents repeated failed creation attempts.
        let neg_calls = AtomicUsize::new(0);
        for name in ["a.lock", "b.lock", "c.lock"] {
            let err = mgr
                .resolve_with_creator(&PathBuf::from(format!(r"D:\{name}")), |_| {
                    neg_calls.fetch_add(1, Ordering::SeqCst);
                    Err("administrator privileges required".to_string())
                })
                .unwrap_err();
            assert!(err.contains("administrator"));
        }
        assert_eq!(neg_calls.load(Ordering::SeqCst), 1);

        // clear() drops cached entries cleanly.
        mgr.clear();
        let after_clear = AtomicUsize::new(0);
        let _ = mgr.resolve_with_creator(Path::new(r"D:\d.lock"), |_| {
            after_clear.fetch_add(1, Ordering::SeqCst);
            Err("still unprivileged".to_string())
        });
        assert_eq!(after_clear.load(Ordering::SeqCst), 1);
    }
}
