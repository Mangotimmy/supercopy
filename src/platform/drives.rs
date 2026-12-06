//! Live enumeration of the machine's drive letters for the topology settings page.
//!
//! The Advanced page used to ask the user to type letters into a free-text box ("CE", "CD,EF"),
//! which is unusable without guessing which letters exist. This module answers that question from
//! the OS: which letters are present, what they are called, what filesystem they carry, which
//! physical disk they live on, and whether that disk spins.

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

use crate::core::path_utils::to_wide;

// `GetDriveTypeW` return values (`winbase.h`). The `windows` crate keeps them under
// `Win32::System::WindowsProgramming`, so the non-duplicate ones used locally are kept here.
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

/// One present drive letter with the details the topology page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveEntry {
    /// Uppercase drive letter, e.g. `C`.
    pub letter: char,
    /// Volume label, empty when the volume has none or the drive is not ready.
    pub label: String,
    /// Filesystem name (`NTFS`, `FAT32`, `exFAT`, `UDF`, …), empty when unreadable.
    pub file_system: String,
    /// `Fixed`, `Removable`, `Network`, `CD-ROM`, `RAM disk`, `Unknown`.
    pub kind: &'static str,
    /// True when media is present (an empty card reader reports the letter but is not ready).
    pub ready: bool,
    /// Physical disk number backing the volume, when it can be determined.
    pub physical_disk: Option<u32>,
    /// `Some(true)` spinning disk, `Some(false)` SSD/NVMe, `None` unknown.
    pub rotational: Option<bool>,
    /// Total size in bytes, 0 when unknown.
    pub total_bytes: u64,
}

impl DriveEntry {
    /// One-line description for a list box: `C:  System (NTFS, 476 GB) · Disk 0 · SSD`.
    pub fn describe(&self) -> String {
        let mut out = format!("{}: ", self.letter);
        if !self.ready {
            return format!("{out}  (未就緒 / not ready)");
        }
        if self.label.is_empty() {
            out.push_str("  (無標籤 / no label)");
        } else {
            out.push_str(&format!("  {}", self.label));
        }
        match self.kind {
            "Cloud" => {
                out.push_str("  (雲端磁碟)");
                return out;
            }
            "Virtual" => {
                if self.file_system.is_empty() {
                    out.push_str("  (虛擬磁碟)");
                } else {
                    out.push_str(&format!("  (虛擬磁碟 · {})", self.file_system));
                }
                return out;
            }
            "Network" => {
                out.push_str(&format!("  (網路磁碟, {})", human_gb(self.total_bytes)));
                return out;
            }
            _ => {}
        }
        out.push_str(&format!("  ({}, {}", self.file_system, human_gb(self.total_bytes)));
        out.push(')');
        if let Some(disk) = self.physical_disk {
            out.push_str(&format!(" \u{00B7} Disk {disk}"));
        }
        match self.rotational {
            Some(true) => out.push_str(" \u{00B7} HDD"),
            Some(false) => out.push_str(" \u{00B7} SSD"),
            None => {}
        }
        if self.kind != "Fixed" {
            out.push_str(&format!(" \u{00B7} {}", self.kind));
        }
        out
    }
}

fn human_gb(bytes: u64) -> String {
    if bytes == 0 {
        return "?".to_string();
    }
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 1.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Queries `GetVolumeInformationW` + `GetDiskFreeSpaceExW` for a single drive root.
/// For potentially slow remote/cloud/virtual drives (`DRIVE_REMOTE` or cloud DOS targets),
/// executes the kernel probe on a bounded helper thread with a 600 ms timeout so a hung
/// SMB share or cloud filter driver (`drivefsext`, `CoreSync`, WebDAV) never stalls the caller.
fn probe_volume_and_space(
    root: &str,
    potentially_slow: bool,
) -> (bool, String, String, bool, u64) {
    let probe = move |root_owned: String| -> (bool, String, String, bool, u64) {
        let root_wide = to_wide(&root_owned);
        let mut label_buf = [0u16; 64];
        let mut fs_buf = [0u16; 32];
        // SAFETY: all out-buffers are sized for their documented maximums.
        let info_ok = unsafe {
            GetVolumeInformationW(
                PCWSTR::from_raw(root_wide.as_ptr()),
                Some(&mut label_buf),
                None,
                None,
                None,
                Some(&mut fs_buf),
            )
        }
        .is_ok();
        let label = if info_ok {
            String::from_utf16_lossy(&label_buf[..label_len(&label_buf)])
        } else {
            String::new()
        };
        let file_system = if info_ok {
            String::from_utf16_lossy(&fs_buf[..label_len(&fs_buf)])
        } else {
            String::new()
        };
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        let mut available: u64 = 0;
        // SAFETY: out-parameters point at live locals.
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR::from_raw(root_wide.as_ptr()),
                Some(&mut available),
                Some(&mut total),
                Some(&mut free),
            )
        }
        .is_ok();
        (info_ok, label, file_system, space_ok, if space_ok { total } else { 0 })
    };

    if !potentially_slow {
        return probe(root.to_owned());
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let root_owned = root.to_owned();
    let _ = std::thread::Builder::new()
        .name("drive-probe".to_owned())
        .spawn(move || {
            let _ = tx.send(probe(root_owned));
        });
    rx.recv_timeout(std::time::Duration::from_millis(600))
        .unwrap_or((false, String::new(), String::new(), false, 0))
}

fn is_potentially_slow_drive(drive_type: u32, dos_target: Option<&str>) -> bool {
    if drive_type == DRIVE_REMOTE || drive_type == DRIVE_CDROM {
        return true;
    }
    if let Some(target) = dos_target {
        let lower = target.to_ascii_lowercase();
        if lower.contains("lanmanredirector")
            || lower.contains("mup\\")
            || lower.contains("webdav")
            || lower.contains("drivefs")
            || lower.contains("google")
            || lower.contains("rclone")
            || lower.contains("winfsp")
            || lower.contains("dokan")
            || lower.contains("cbFS")
            || lower.contains("cbfs")
            || lower.contains("cloud")
        {
            return true;
        }
    }
    false
}

/// Enumerates every present drive letter, sorted alphabetically.
///
/// Never fails: a drive that cannot be queried (empty card reader, permission-restricted network
/// share, or hung cloud filter driver) is still returned with `ready = false` so the user can see
/// and select the letter without blocking the caller indefinitely.
pub fn enumerate_drives() -> Vec<DriveEntry> {
    // SAFETY: GetLogicalDrives takes no parameters and returns a bitmask.
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();

    for index in 0..26u32 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let letter = (b'A' + index as u8) as char;
        let root = format!("{letter}:\\");
        let root_wide = to_wide(&root);

        // SAFETY: the root path is NUL-terminated and outlives the call.
        let drive_type = unsafe { GetDriveTypeW(PCWSTR::from_raw(root_wide.as_ptr())) };

        // Pure kernel object-namespace lookup (never blocks on SMB/cloud filter drivers).
        let dos_target = crate::platform::topology::query_dos_device_target(letter);
        let slow = is_potentially_slow_drive(drive_type, dos_target.as_deref());
        let (info_ok, label, file_system, space_ok, total) = probe_volume_and_space(&root, slow);

        let physical_disk = if slow {
            None
        } else {
            crate::platform::topology::get_drive_device_number(letter)
        };
        let kind = crate::platform::topology::classify_drive_kind(
            drive_type,
            dos_target.as_deref(),
            &label,
            &file_system,
            physical_disk,
        );
        let ready = info_ok
            || drive_type == DRIVE_FIXED
            || drive_type == DRIVE_REMOTE
            || kind == "Cloud"
            || kind == "Virtual";
        let rotational = if physical_disk.is_some() {
            crate::platform::topology::is_rotational(letter)
        } else {
            None
        };

        drives.push(DriveEntry {
            letter,
            label,
            file_system,
            kind,
            ready: ready && space_ok,
            physical_disk,
            rotational,
            total_bytes: total,
        });
    }

    drives
}

/// Length of a NUL-terminated UTF-16 buffer's payload.
fn label_len(buf: &[u16]) -> usize {
    buf.iter().position(|&c| c == 0).unwrap_or(buf.len())
}

/// Parses a topology letter string ("CE", "cd", "C E") into uppercase letters, preserving order.
pub fn letters_from_string(value: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for ch in value.chars() {
        if ch.is_ascii_alphabetic() {
            let upper = ch.to_ascii_uppercase();
            if !out.contains(&upper) {
                out.push(upper);
            }
        }
    }
    out
}

/// Serializes letters back into the settings format ("CE").
pub fn string_from_letters(letters: &[char]) -> String {
    letters.iter().collect()
}

/// Appends drive groups, each group a set of letters, e.g. `["CD"], ["EF"]` -> `"CD,EF"`.
///
/// Existing groups are preserved and duplicate groups are not added twice.
pub fn append_group(existing: &str, group_letters: &[char]) -> String {
    if group_letters.is_empty() {
        return existing.to_string();
    }
    let mut group: Vec<char> = group_letters.iter().map(|c| c.to_ascii_uppercase()).collect();
    group.sort_unstable();
    group.dedup();
    let group_str: String = group.iter().collect();

    let mut groups: Vec<String> = existing
        .split(',')
        .map(|part| {
            let mut letters = letters_from_string(part);
            letters.sort_unstable();
            letters.iter().collect::<String>()
        })
        .filter(|part| !part.is_empty())
        .collect();

    if groups.iter().any(|g| g == &group_str) {
        return groups.join(",");
    }
    groups.push(group_str);
    groups.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_normalized_deduplicated_and_ordered() {
        assert_eq!(letters_from_string("ce"), vec!['C', 'E']);
        assert_eq!(letters_from_string("C E;c"), vec!['C', 'E']);
        assert_eq!(letters_from_string(""), Vec::<char>::new());
        assert_eq!(string_from_letters(&['C', 'E']), "CE");
    }

    #[test]
    fn groups_are_appended_without_duplicates() {
        assert_eq!(append_group("", &['C', 'D']), "CD");
        assert_eq!(append_group("CD", &['E', 'F']), "CD,EF");
        assert_eq!(append_group("CD,EF", &['D', 'C']), "CD,EF");
        assert_eq!(append_group("CD", &[]), "CD");
        // Letters inside one group are sorted so "DC" and "CD" are the same group.
        assert_eq!(append_group("", &['D', 'C']), "CD");
    }

    #[test]
    fn enumeration_returns_at_least_the_system_drive() {
        let drives = enumerate_drives();
        assert!(!drives.is_empty(), "a Windows machine always has at least one drive letter");
        for drive in &drives {
            assert!(drive.letter.is_ascii_uppercase());
            assert!(!drive.kind.is_empty());
        }
        // The description must never be empty (the list box shows it verbatim).
        for drive in &drives {
            assert!(!drive.describe().is_empty());
        }
    }
}
