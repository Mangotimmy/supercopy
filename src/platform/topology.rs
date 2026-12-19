//! Storage drive topology detection (Same HDD vs Diff HDD).
//!
//! Queries physical device numbers via `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`
//! (with strict virtual/cloud drive exclusions) and `IOCTL_STORAGE_GET_DEVICE_NUMBER`
//! to detect whether source and destination reside on the same physical spindle/drive.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetVolumeInformationW, QueryDosDeviceW, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::core::path_utils::to_wide;

const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D1080;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x00560000;

const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct StorageDeviceNumber {
    device_type: u32,
    device_number: u32,
    partition_number: u32,
}

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct DiskExtent {
    disk_number: u32,
    starting_offset: i64,
    extent_length: i64,
}

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct VolumeDiskExtents8 {
    number_of_disk_extents: u32,
    extents: [DiskExtent; 8],
}

/// HDD transfer topology mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HddMode {
    /// Auto-detect whether source and destination are on the same physical disk.
    Auto,
    /// Force Same-HDD mode (sequential ping-pong buffer transfer).
    SameHdd,
    /// Force Diff-HDD mode (asynchronous concurrent read/write pipeline).
    DiffHdd,
}

impl HddMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SameHdd => "same_hdd",
            Self::DiffHdd => "diff_hdd",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "same_hdd" | "same" => Self::SameHdd,
            "diff_hdd" | "diff" => Self::DiffHdd,
            _ => Self::Auto,
        }
    }
}

/// Extracts the drive letter from a path, e.g. "C:\foo" -> Some('C').
pub fn extract_drive_letter(path: &str) -> Option<char> {
    let trimmed = path.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let ch = (bytes[0] as char).to_ascii_uppercase();
        if ch.is_ascii_alphabetic() {
            return Some(ch);
        }
    }
    None
}

/// Returns the Win32 `QueryDosDeviceW` target for a drive letter (e.g. `\Device\HarddiskVolume3`).
pub fn query_dos_device_target(drive_letter: char) -> Option<String> {
    let name = format!("{}:", drive_letter.to_ascii_uppercase());
    let wide = to_wide(&name);
    let mut buf = [0u16; 512];
    let len = unsafe { QueryDosDeviceW(PCWSTR::from_raw(wide.as_ptr()), Some(&mut buf)) };
    if len == 0 {
        return None;
    }
    let slice = &buf[..(len as usize).min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let target = String::from_utf16_lossy(&slice[..end]).trim().to_owned();
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

/// True when the DOS device target represents a virtual/FUSE/subst/network mount rather than a physical disk.
pub fn is_virtual_dos_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.starts_with(r"\??\") {
        return true;
    }
    const VIRTUAL_MARKERS: [&str; 16] = [
        "winfsp",
        "dokan",
        "googledrive",
        "drivefs",
        "cbfs",
        "rclone",
        "projflt",
        "cloud",
        "boxfs",
        "dropbox",
        "pcloud",
        "webdav",
        "mup",
        "lanmanredirector",
        "hgfs",
        "vboxsvr",
    ];
    if VIRTUAL_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    !(lower.starts_with(r"\device\harddiskvolume")
        || lower.starts_with(r"\device\harddisk")
        || lower.starts_with(r"\device\volume"))
}

/// True when the DOS device target belongs to a cloud storage mounter.
pub fn is_cloud_dos_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    const CLOUD_MARKERS: [&str; 9] = [
        "googledrive",
        "drivefs",
        "cloud",
        "dropbox",
        "boxfs",
        "pcloud",
        "onedrive",
        "rclone",
        "webdav",
    ];
    CLOUD_MARKERS.iter().any(|m| lower.contains(m))
}

/// True when a drive label or filesystem name indicates a cloud drive mount.
pub fn is_cloud_label_or_fs(label: &str, file_system: &str) -> bool {
    let lbl = label.trim().to_ascii_lowercase();
    let fs = file_system.trim().to_ascii_lowercase();
    const CLOUD_FS: [&str; 5] = ["googledrive", "drivefs", "cloud", "rclone", "webdav"];
    if CLOUD_FS.iter().any(|m| fs.contains(m)) {
        return true;
    }
    const CLOUD_LABELS: [&str; 9] = [
        "google drive",
        "googledrive",
        "onedrive",
        "dropbox",
        "icloud",
        "pcloud",
        "mega",
        "box drive",
        "nextcloud",
    ];
    CLOUD_LABELS.iter().any(|m| lbl.contains(m))
}

/// True when the filesystem string indicates a virtual/FUSE filesystem rather than raw disk storage.
pub fn is_virtual_fs(file_system: &str) -> bool {
    let fs = file_system.trim().to_ascii_lowercase();
    const VIRTUAL_FS: [&str; 12] = [
        "dokan",
        "winfsp",
        "fuse",
        "cbfs",
        "virtual",
        "ramdisk",
        "imdisk",
        "veracrypt",
        "truecrypt",
        "hgfs",
        "vboxsharedfolder",
        "owncloud",
    ];
    VIRTUAL_FS.iter().any(|m| fs.contains(m))
}

/// Returns `true` when `path` targets a WSL2 Plan 9 (9P) share (`\\wsl$\...`,
/// `\\wsl.localhost\...`, or extended `\\?\UNC\wsl$\...` / `\\?\UNC\wsl.localhost\...`).
pub fn is_wsl_path(path: &str) -> bool {
    let normalized = path.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix(r"\\?\unc\") {
        r
    } else if let Some(r) = lower.strip_prefix(r"\\") {
        r
    } else {
        return false;
    };
    rest.starts_with("wsl$\\")
        || rest == "wsl$"
        || rest.starts_with("wsl.localhost\\")
        || rest == "wsl.localhost"
}

/// Returns `true` when `path` resides on a `DRIVE_CDROM` volume (physical optical drive or
/// mounted `.iso` virtual drive).
pub fn is_cdrom_drive(path: &str) -> bool {
    let Some(letter) = extract_drive_letter(path) else {
        return false;
    };
    let root = format!("{letter}:\\");
    let wide = to_wide(&root);
    // SAFETY: `wide` is NUL-terminated.
    unsafe { GetDriveTypeW(PCWSTR::from_raw(wide.as_ptr())) == DRIVE_CDROM }
}

/// Classifies a drive into `"Cloud"`, `"Virtual"`, `"Network"`, `"CD-ROM"`, `"RAM disk"`,
/// `"Removable"`, `"Fixed"`, `"No root"`, or `"Unknown"`.
pub fn classify_drive_kind(
    drive_type: u32,
    dos_target: Option<&str>,
    label: &str,
    file_system: &str,
    physical_disk: Option<u32>,
) -> &'static str {
    if is_cloud_label_or_fs(label, file_system)
        || dos_target.is_some_and(is_cloud_dos_target)
    {
        return "Cloud";
    }
    if drive_type == DRIVE_RAMDISK {
        return "RAM disk";
    }
    if drive_type == DRIVE_CDROM {
        return "CD-ROM";
    }
    if drive_type == DRIVE_REMOTE {
        return "Network";
    }
    if is_virtual_fs(file_system) || dos_target.is_some_and(is_virtual_dos_target) {
        return "Virtual";
    }
    if (drive_type == DRIVE_FIXED || drive_type == DRIVE_REMOVABLE) && physical_disk.is_none() {
        return "Virtual";
    }
    match drive_type {
        DRIVE_FIXED => "Fixed",
        DRIVE_REMOVABLE => "Removable",
        DRIVE_NO_ROOT_DIR => "No root",
        _ => "Unknown",
    }
}

fn query_volume_label_and_fs(drive_letter: char) -> (String, String) {
    let root = format!("{}:\\", drive_letter.to_ascii_uppercase());
    let root_wide = to_wide(&root);
    let mut label_buf = [0u16; 64];
    let mut fs_buf = [0u16; 32];
    let ok = unsafe {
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
    if !ok {
        return (String::new(), String::new());
    }
    let len_of = |buf: &[u16]| buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    (
        String::from_utf16_lossy(&label_buf[..len_of(&label_buf)]),
        String::from_utf16_lossy(&fs_buf[..len_of(&fs_buf)]),
    )
}

fn get_volume_disk_extent_number(handle: HANDLE) -> Option<u32> {
    let mut extents = VolumeDiskExtents8::default();
    let mut bytes_returned = 0u32;
    let res = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(&mut extents as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<VolumeDiskExtents8>() as u32,
            Some(&mut bytes_returned),
            None,
        )
    };
    let ok = res.is_ok()
        || res
            .err()
            .is_some_and(|e| e.code().0 as u32 == ERROR_MORE_DATA.0 || e.code() == ERROR_MORE_DATA.to_hresult());
    if ok && extents.number_of_disk_extents >= 1 && extents.extents[0].extent_length > 0 {
        Some(extents.extents[0].disk_number)
    } else {
        None
    }
}

/// Queries the physical device number (e.g. 0 for PhysicalDrive0) for a given drive letter.
///
/// Virtual, FUSE/WinFsp/Dokan, cloud (`Google Drive`, `OneDrive`, etc.), and network mounts
/// always return `None` so they are never grouped onto physical `Disk 0`.
pub fn get_drive_device_number(drive_letter: char) -> Option<u32> {
    let upper = drive_letter.to_ascii_uppercase();
    let root = format!("{upper}:\\");
    let root_wide = to_wide(&root);
    let drive_type = unsafe { GetDriveTypeW(PCWSTR::from_raw(root_wide.as_ptr())) };
    if drive_type != DRIVE_FIXED && drive_type != DRIVE_REMOVABLE {
        return None;
    }

    let dos_target = query_dos_device_target(upper);
    if dos_target.as_deref().is_some_and(is_virtual_dos_target) {
        return None;
    }
    let (label, file_system) = query_volume_label_and_fs(upper);
    if is_cloud_label_or_fs(&label, &file_system) || is_virtual_fs(&file_system) {
        return None;
    }

    let device_path = format!("\\\\.\\{upper}:");
    let device_wide = to_wide(&device_path);

    unsafe {
        // Query device with 0 access mask (does not require administrator rights)
        let handle_result = CreateFileW(
            PCWSTR::from_raw(device_wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE(std::ptr::null_mut()),
        );

        let Ok(handle) = handle_result else {
            return None;
        };

        // Prefer genuine physical volume extents so FUSE/virtual disk drivers cannot spoof Disk 0.
        if let Some(disk_num) = get_volume_disk_extent_number(handle) {
            let _ = CloseHandle(handle);
            return Some(disk_num);
        }

        // Removable media with a real `\Device\Harddisk...` target may lack partition extents on
        // superfloppy/MBR-less USB sticks; fallback to storage device number only for those.
        let allow_storage_fallback = drive_type == DRIVE_REMOVABLE
            && dos_target
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().starts_with(r"\device\harddisk"));

        let out = if allow_storage_fallback {
            let mut sdn = StorageDeviceNumber::default();
            let mut bytes_returned = 0u32;
            let ok = DeviceIoControl(
                handle,
                IOCTL_STORAGE_GET_DEVICE_NUMBER,
                None,
                0,
                Some(&mut sdn as *mut _ as *mut std::ffi::c_void),
                std::mem::size_of::<StorageDeviceNumber>() as u32,
                Some(&mut bytes_returned),
                None,
            );
            if ok.is_ok() {
                Some(sdn.device_number)
            } else {
                None
            }
        } else {
            None
        };

        let _ = CloseHandle(handle);
        out
    }
}

/// Detects whether `source` and `destination` are confirmed to be on the same physical drive.
pub fn is_same_physical_drive(source: &str, destination: &str) -> bool {
    let src_letter = match extract_drive_letter(source) {
        Some(c) => c,
        None => return false,
    };
    let dst_letter = match extract_drive_letter(destination) {
        Some(c) => c,
        None => return false,
    };

    if src_letter == dst_letter {
        return true;
    }

    match (get_drive_device_number(src_letter), get_drive_device_number(dst_letter)) {
        (Some(src_num), Some(dst_num)) => src_num == dst_num,
        _ => false,
    }
}

/// User-defined topology overrides ("Drive Settings" page).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TopologyConfig {
    /// Drive letters that always run in parallel, e.g. `CE`.
    pub parallel_drives: String,
    /// Manual physical drive groups, e.g. `CD,EF`.
    pub drive_groups: String,
    /// Network grouping: 0 = same share, 1 = same server, 2 = all UNC paths.
    pub unc_policy: u8,
}

/// Upper-case drive letters found in `text` (separators are ignored).
pub fn parse_letters(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Parses `CD,EF` into `[['C','D'],['E','F']]`.
pub fn parse_groups(text: &str) -> Vec<Vec<char>> {
    text.split([',', ';', ' '])
        .map(parse_letters)
        .filter(|group| !group.is_empty())
        .collect()
}

/// Splits a UNC path into `(server, share)` (lower-cased).
pub fn unc_parts(path: &str) -> Option<(String, String)> {
    let rest = path.trim().strip_prefix("\\\\")?;
    let mut parts = rest.split(['\\', '/']);
    let server = parts.next()?.to_ascii_lowercase();
    let share = parts.next().unwrap_or("").to_ascii_lowercase();
    if server.is_empty() {
        None
    } else {
        Some((server, share))
    }
}

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D1400;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional: [u8; 1],
}

#[repr(C)]
#[derive(Default)]
struct DeviceSeekPenaltyDescriptor {
    version: u32,
    size: u32,
    incurs_seek_penalty: u8,
}

/// `Some(true)` for spinning disks, `Some(false)` for SSD/NVMe, `None` when unknown.
pub fn is_rotational(drive_letter: char) -> Option<bool> {
    get_drive_device_number(drive_letter)?;
    let device_path = format!("\\\\.\\{}:", drive_letter.to_ascii_uppercase());
    let device_wide = to_wide(&device_path);
    unsafe {
        let handle = CreateFileW(
            PCWSTR::from_raw(device_wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE(std::ptr::null_mut()),
        )
        .ok()?;
        let query = StoragePropertyQuery {
            property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
            query_type: 0,
            additional: [0],
        };
        let mut descriptor = DeviceSeekPenaltyDescriptor::default();
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const std::ffi::c_void),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            Some(&mut descriptor as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
            Some(&mut returned),
            None,
        );
        let _ = CloseHandle(handle);
        if ok.is_ok() {
            Some(descriptor.incurs_seek_penalty != 0)
        } else {
            None
        }
    }
}

/// Decides whether the source and destination share one physical device, honoring the manual
/// groups and the UNC policy.
pub fn same_physical_with_config(source: &str, destination: &str, cfg: &TopologyConfig) -> bool {
    if let (Some(s), Some(d)) = (extract_drive_letter(source), extract_drive_letter(destination)) {
        if s == d {
            return true;
        }
        if parse_groups(&cfg.drive_groups)
            .iter()
            .any(|group| group.contains(&s) && group.contains(&d))
        {
            return true;
        }
        return is_same_physical_drive(source, destination);
    }
    if let (Some((s_server, s_share)), Some((d_server, d_share))) =
        (unc_parts(source), unc_parts(destination))
    {
        return match cfg.unc_policy {
            1 => s_server == d_server,
            2 => true,
            _ => s_server == d_server && s_share == d_share,
        };
    }
    false
}

/// True when transfers between `source` and `destination` must run one file at a time to avoid
/// head thrashing: the manual parallel list always wins, then the mode decides; `Auto` only
/// serializes same-device spinning disks and network shares.
pub fn should_serialize(mode: HddMode, source: &str, destination: &str, cfg: &TopologyConfig) -> bool {
    let parallel = parse_letters(&cfg.parallel_drives);
    for path in [source, destination] {
        if let Some(letter) = extract_drive_letter(path) {
            if parallel.contains(&letter) {
                return false;
            }
        }
    }
    match mode {
        HddMode::DiffHdd => false,
        HddMode::SameHdd => true,
        HddMode::Auto => {
            if !same_physical_with_config(source, destination, cfg) {
                return false;
            }
            match extract_drive_letter(source) {
                Some(letter) => is_rotational(letter) != Some(false),
                None => true, // network shares: serialize
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_drive_letter() {
        assert_eq!(extract_drive_letter(r"C:\test\folder"), Some('C'));
        assert_eq!(extract_drive_letter(r"d:\files"), Some('D'));
        assert_eq!(extract_drive_letter(r"\\server\share"), None);
        assert_eq!(extract_drive_letter("ftp://example.com"), None);
    }

    #[test]
    fn test_same_drive_letter_is_same_physical() {
        assert!(is_same_physical_drive(r"C:\source", r"C:\dest"));
    }

    #[test]
    fn test_hdd_mode_parsing() {
        assert_eq!(HddMode::parse("auto"), HddMode::Auto);
        assert_eq!(HddMode::parse("same_hdd"), HddMode::SameHdd);
        assert_eq!(HddMode::parse("diff_hdd"), HddMode::DiffHdd);
    }

    #[test]
    fn groups_parse_and_override_physical_detection() {
        assert_eq!(parse_groups("CD,ef"), vec![vec!['C', 'D'], vec!['E', 'F']]);
        let cfg = TopologyConfig { drive_groups: "CD".into(), ..Default::default() };
        assert!(same_physical_with_config(r"C:\a", r"D:\b", &cfg));
    }

    #[test]
    fn unc_policy_controls_grouping() {
        let a = r"\\srv\one\x";
        let b = r"\\srv\two\y";
        let share = TopologyConfig { unc_policy: 0, ..Default::default() };
        let server = TopologyConfig { unc_policy: 1, ..Default::default() };
        let all = TopologyConfig { unc_policy: 2, ..Default::default() };
        assert!(!same_physical_with_config(a, b, &share));
        assert!(same_physical_with_config(a, b, &server));
        assert!(same_physical_with_config(a, r"\\other\z\w", &all));
    }

    #[test]
    fn parallel_list_and_forced_modes_decide_serialization() {
        let cfg = TopologyConfig { parallel_drives: "C".into(), ..Default::default() };
        assert!(!should_serialize(HddMode::SameHdd, r"C:\a", r"D:\b", &cfg));
        let none = TopologyConfig::default();
        assert!(should_serialize(HddMode::SameHdd, r"C:\a", r"D:\b", &none));
        assert!(!should_serialize(HddMode::DiffHdd, r"C:\a", r"C:\b", &none));
    }

    #[test]
    fn virtual_and_cloud_drives_are_excluded_from_physical_disks() {
        assert_eq!(std::mem::size_of::<DiskExtent>(), 24);
        assert_eq!(std::mem::size_of::<VolumeDiskExtents8>(), 8 + 8 * 24);

        assert!(!is_virtual_dos_target(r"\Device\HarddiskVolume3"));
        assert!(is_virtual_dos_target(r"\Device\WinFsp.GoogleDrive\My Drive"));
        assert!(is_virtual_dos_target(r"\??\C:\Users\demo\Synced"));
        assert!(is_cloud_label_or_fs("Google Drive", "FAT32"));
        assert!(is_cloud_label_or_fs("Work", "GoogleDriveFS"));
        assert!(is_virtual_fs("Dokan"));
        assert!(!is_cloud_label_or_fs("os", "NTFS"));

        assert_eq!(
            classify_drive_kind(
                DRIVE_FIXED,
                Some(r"\Device\WinFsp.GoogleDrive"),
                "Google Drive",
                "FAT32",
                None
            ),
            "Cloud"
        );
        assert_eq!(
            classify_drive_kind(
                DRIVE_FIXED,
                Some(r"\Device\HarddiskVolume3"),
                "os",
                "NTFS",
                Some(0)
            ),
            "Fixed"
        );
        assert_eq!(
            classify_drive_kind(
                DRIVE_FIXED,
                Some(r"\Device\Volume{1111}"),
                "RamDisk",
                "Dokan",
                None
            ),
            "Virtual"
        );
    }

    #[test]
    fn wsl_path_detection_handles_standard_and_extended_unc() {
        assert!(is_wsl_path(r"\\wsl$\Ubuntu\home\user\project"));
        assert!(is_wsl_path(r"\\WSL.LOCALHOST\Debian\etc\hosts"));
        assert!(is_wsl_path(r"\\?\UNC\wsl$\Ubuntu\var\log"));
        assert!(is_wsl_path(r"\\?\UNC\wsl.localhost\Arch\tmp"));
        assert!(is_wsl_path("//wsl.localhost/Ubuntu/home"));
        assert!(!is_wsl_path(r"\\fileserver\share\wsl$\file.txt"));
        assert!(!is_wsl_path(r"C:\wsl$\file.txt"));
    }
}


/// Reported filesystem capabilities, independent of a drive's media type.
#[derive(Clone, Debug, Default)]
pub struct VolumeCapabilities {
    pub filesystem: String,
    pub supports_ads: bool,
    pub supports_acl: bool,
    pub supports_case_sensitive_names: bool,
    pub read_only: bool,
    pub optical: bool,
}

pub fn volume_capabilities(drive: char) -> Option<VolumeCapabilities> {
    let name = to_wide(&format!("{}:\\", drive.to_ascii_uppercase()));
    let mut fs = [0u16; 64];
    let mut flags = 0;
    unsafe {
        GetVolumeInformationW(PCWSTR::from_raw(name.as_ptr()), None, None, None, Some(&mut flags), Some(&mut fs))
    }.ok()?;
    let filesystem = String::from_utf16_lossy(&fs[..fs.iter().position(|&v| v == 0).unwrap_or(fs.len())]);
    Some(VolumeCapabilities {
        optical: filesystem.eq_ignore_ascii_case("UDF") || filesystem.eq_ignore_ascii_case("CDFS"),
        filesystem,
        supports_ads: flags & 0x0004_0000 != 0, // FILE_NAMED_STREAMS
        supports_acl: flags & 0x0000_0008 != 0, // FILE_PERSISTENT_ACLS
        supports_case_sensitive_names: flags & 0x0000_0001 != 0,
        read_only: flags & 0x0008_0000 != 0,
    })
}
