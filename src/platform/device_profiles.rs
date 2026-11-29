//! Device-insert profiles: auto-run a job when a named USB/SD volume arrives (Feature #7).
//!
//! Queries volume labels and serial numbers via `GetVolumeInformationW`, enumerates removable
//! drives via `GetLogicalDrives` + `GetDriveTypeW`, decodes `WM_DEVICECHANGE`
//! `DEV_BROADCAST_VOLUME::dbcv_unitmask`, and matches arriving drives against saved profiles.

use std::fs;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

use crate::core::path_utils::to_wide;

const DRIVE_REMOVABLE: u32 = 2;

/// Identity of a mounted Windows volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeIdentity {
    /// Drive root such as `"E:\\"`.
    pub root: String,
    /// Volume label (may be empty).
    pub label: String,
    /// Volume serial number formatted as `XXXX-XXXX`.
    pub serial_hex: String,
    /// File system name (e.g. `"NTFS"`, `"exFAT"`, `"FAT32"`).
    pub filesystem: String,
    /// `true` if `GetDriveTypeW` reports `DRIVE_REMOVABLE`.
    pub removable: bool,
}

/// Rule binding a removable volume to a saved SuperCopy job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceProfile {
    pub name: String,
    /// Optional case-insensitive volume label match (empty = wildcard).
    pub volume_label: String,
    /// Optional case-insensitive volume serial match `XXXX-XXXX` (empty = wildcard).
    pub serial_hex: String,
    /// Saved job name in `jobs.json` to execute on arrival.
    pub job_name: String,
    /// When `true`, launch automatically; when `false`, prompt first.
    pub auto_run: bool,
    pub enabled: bool,
}

impl DeviceProfile {
    /// Returns `true` if this enabled profile matches `volume`.
    pub fn matches(&self, volume: &VolumeIdentity) -> bool {
        if !self.enabled {
            return false;
        }
        if self.volume_label.is_empty() && self.serial_hex.is_empty() {
            return false;
        }
        let label_ok = self.volume_label.is_empty()
            || self.volume_label.eq_ignore_ascii_case(&volume.label);
        let serial_ok = self.serial_hex.is_empty()
            || self.serial_hex.eq_ignore_ascii_case(&volume.serial_hex);
        label_ok && serial_ok
    }
}

/// Queries the label, serial number, and filesystem of a drive root (e.g. `"C:\\"`).
pub fn query_volume_identity(root: &str) -> Option<VolumeIdentity> {
    let norm = if root.ends_with('\\') {
        root.to_string()
    } else {
        format!("{root}\\")
    };
    let root_w = to_wide(&norm);
    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 64];
    let mut serial = 0u32;
    let mut max_comp = 0u32;
    let mut flags = 0u32;

    // SAFETY: buffers are valid and sized accurately; root_w is NUL-terminated.
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR::from_raw(root_w.as_ptr()),
            Some(&mut label_buf),
            Some(&mut serial),
            Some(&mut max_comp),
            Some(&mut flags),
            Some(&mut fs_buf),
        )
    }
    .is_ok();
    if !ok {
        return None;
    }

    // SAFETY: root_w is NUL-terminated.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR::from_raw(root_w.as_ptr())) };

    let label = wide_z_to_string(&label_buf);
    let filesystem = wide_z_to_string(&fs_buf);
    let serial_hex = format!("{:04X}-{:04X}", (serial >> 16) & 0xFFFF, serial & 0xFFFF);

    Some(VolumeIdentity {
        root: norm,
        label,
        serial_hex,
        filesystem,
        removable: drive_type == DRIVE_REMOVABLE,
    })
}

/// Decodes the 26-bit `DEV_BROADCAST_VOLUME::dbcv_unitmask` from `WM_DEVICECHANGE`
/// (`DBT_DEVICEARRIVAL`) into drive root strings (`"D:\\"`, `"E:\\"`, ...).
pub fn decode_device_arrival_drives(unitmask: u32) -> Vec<String> {
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (unitmask & (1u32 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            drives.push(format!("{letter}:\\"));
        }
    }
    drives
}

/// Enumerates all currently mounted removable volumes (USB drives, SD cards).
pub fn enumerate_removable_volumes() -> Vec<VolumeIdentity> {
    // SAFETY: pure Win32 bitmask query.
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for root in decode_device_arrival_drives(mask) {
        if let Some(vol) = query_volume_identity(&root) {
            if vol.removable {
                out.push(vol);
            }
        }
    }
    out
}

/// Finds all enabled profiles matching an arriving volume.
pub fn match_device_profiles<'a>(
    profiles: &'a [DeviceProfile],
    volume: &VolumeIdentity,
) -> Vec<&'a DeviceProfile> {
    profiles.iter().filter(|p| p.matches(volume)).collect()
}

/// Saves device profiles to a TSV file.
pub fn save_device_profiles(path: &Path, profiles: &[DeviceProfile]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let mut out = String::new();
    for p in profiles {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            p.name.replace(['\t', '\r', '\n'], " "),
            p.volume_label.replace(['\t', '\r', '\n'], " "),
            p.serial_hex.replace(['\t', '\r', '\n'], " "),
            p.job_name.replace(['\t', '\r', '\n'], " "),
            if p.auto_run { 1 } else { 0 },
            if p.enabled { 1 } else { 0 },
        ));
    }
    fs::write(path, out).map_err(|e| format!("write device profiles: {e}"))
}

/// Loads device profiles from a TSV file.
pub fn load_device_profiles(path: &Path) -> Result<Vec<DeviceProfile>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path).map_err(|e| format!("read device profiles: {e}"))?;
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 6 {
            out.push(DeviceProfile {
                name: parts[0].to_string(),
                volume_label: parts[1].to_string(),
                serial_hex: parts[2].to_string(),
                job_name: parts[3].to_string(),
                auto_run: parts[4] != "0",
                enabled: parts[5] != "0",
            });
        }
    }
    Ok(out)
}

fn wide_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
