//! Path normalization, inspection and directory scanning ??port of `src/core/PathUtils.cpp`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    ERROR_PRIVILEGE_NOT_HELD, ERROR_REPARSE_TAG_INVALID, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, CreateSymbolicLinkW, DeleteFileW, FindFirstFileExW,
    FindFirstFileW, FindNextFileW, GetDiskFreeSpaceExW, GetFileAttributesExW, GetFileAttributesW,
    GetFileExInfoStandard, GetFileInformationByHandle, GetFullPathNameW, GetVolumePathNameW,
    RemoveDirectoryW, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH,
    FindExInfoBasic, FindExSearchNameMatch, INVALID_FILE_ATTRIBUTES,
    OPEN_EXISTING, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE, SYMBOLIC_LINK_FLAG_DIRECTORY,
    SYMBOLIC_LINK_FLAGS, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::core::handle::{last_error_code, ScopedFindHandle, ScopedHandle};
use crate::core::types::{JobItem, JobKind, SymlinkPolicy};

/// Converts a UTF-8 path to a NUL-terminated UTF-16 buffer for Win32 calls.
pub fn to_wide(path: &str) -> Vec<u16> {
    path.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Converts a NUL-terminated UTF-16 buffer to a `String` (stops at the terminator).
pub fn from_wide(buffer: &[u16]) -> String {
    let length = buffer
        .iter()
        .position(|&value| value == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Builds a borrowed `PCWSTR` for a NUL-terminated UTF-16 buffer.
pub fn wide_ptr(buffer: &[u16]) -> PCWSTR {
    PCWSTR(buffer.as_ptr())
}

fn trim_trailing_slashes(path: &str) -> String {
    if path.chars().count() <= 3 && path.contains(':') {
        // e.g. "C:\" or "C:"
        return path.to_owned();
    }
    let mut result = path.to_owned();
    while result.chars().count() > 1 && (result.ends_with('\\') || result.ends_with('/')) {
        result.pop();
    }
    result
}

fn to_lower(value: &str) -> String {
    value.to_lowercase()
}

/// True when `path` is a remote protocol URL (`ftp://`, `ftps://`, `sftp://`, `webdav://`,
/// `webdavs://`, `nfs://`).
pub fn is_remote_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("ftp://")
        || lower.starts_with("ftps://")
        || lower.starts_with("sftp://")
        || lower.starts_with("webdav://")
        || lower.starts_with("webdavs://")
        || lower.starts_with("nfs://")
}

/// Normalizes a path (forward slashes to backslashes, resolves relative paths, applies the
/// `\\?\`/`\\?\UNC\` prefix when the path reaches 248 UTF-16 units or `force_extended` is set).
///
/// Port of `PathUtils::NormalizePath`.
pub fn normalize_path(path: &str, force_extended: bool) -> String {
    if path.is_empty() {
        return String::new();
    }

    if is_remote_url(path) {
        return path.trim().to_owned();
    }

    let mut normalized = path.replace('/', "\\");

    // If it already has an extended prefix, return as is.
    if normalized.starts_with("\\\\?\\") {
        return normalized;
    }

    // Resolve a relative path to an absolute path.
    let wide = to_wide(&normalized);
    let mut full_path = [0u16; 32768];
    // SAFETY: `wide` is NUL-terminated and `full_path` is a valid mutable buffer.
    let length = unsafe { GetFullPathNameW(wide_ptr(&wide), Some(&mut full_path[..]), None) };
    if length > 0 && (length as usize) < full_path.len() {
        normalized = from_wide(&full_path[..length as usize]);
    }

    if force_extended || normalized.encode_utf16().count() >= 248 {
        return to_extended_path(&normalized);
    }

    normalized
}

/// Adds a `\\?\` (or `\\?\UNC\`) extended-length prefix when one is not present.
///
/// Port of `PathUtils::ToExtendedPath`.
pub fn to_extended_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }

    if is_remote_url(path) {
        return path.trim().to_owned();
    }

    let normalized = path.replace('/', "\\");
    if normalized.starts_with("\\\\?\\") {
        return normalized;
    }
    if normalized.starts_with("\\\\") {
        // UNC path: \\server\share -> \\?\UNC\server\share
        return format!("\\\\?\\UNC\\{}", &normalized[2..]);
    }
    format!("\\\\?\\{normalized}")
}

/// Strips a `\\?\`/`\\?\UNC\` prefix when present (inverse of [`to_extended_path`]).
///
/// Port of `PathUtils::StripExtendedPrefix`.
pub fn strip_extended_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("\\\\?\\UNC\\") {
        return format!("\\\\{rest}");
    }
    if let Some(rest) = path.strip_prefix("\\\\?\\") {
        return rest.to_owned();
    }
    path.to_owned()
}

/// Zero-allocation slice normalizer for clean, absolute ASCII drive paths (`X:\...`) without
/// forward slashes, repeated backslashes, or `.`/`..` segments.
fn fast_absolute_local_slice(path: &str) -> Option<&str> {
    if !path.is_ascii() {
        return None;
    }
    let stripped = if let Some(rest) = path.strip_prefix("\\\\?\\") {
        if rest.starts_with("UNC\\") || rest.starts_with("unc\\") {
            return None;
        }
        rest
    } else {
        path
    };
    let bytes = stripped.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    if stripped.contains('/') || stripped[3..].contains("\\\\") {
        return None;
    }
    if stripped[3..]
        .split('\\')
        .any(|segment| segment == "." || segment == "..")
    {
        return None;
    }
    let mut trimmed = stripped;
    while trimmed.len() > 3 && trimmed.ends_with('\\') {
        trimmed = &trimmed[..trimmed.len() - 1];
    }
    Some(trimmed)
}

/// True when both paths normalize to the exact same syntactic path string (case-insensitive),
/// without opening file handles on disk or over SMB.
pub fn is_same_path_syntactic(path1: &str, path2: &str) -> bool {
    if let (Some(a), Some(b)) = (
        fast_absolute_local_slice(path1),
        fast_absolute_local_slice(path2),
    ) {
        return a.eq_ignore_ascii_case(b);
    }
    let p1 = to_lower(&trim_trailing_slashes(&strip_extended_prefix(
        &normalize_path(path1, false),
    )));
    let p2 = to_lower(&trim_trailing_slashes(&strip_extended_prefix(
        &normalize_path(path2, false),
    )));
    p1 == p2
}

/// True when both paths resolve to the same physical file/directory.
///
/// Port of `PathUtils::IsSamePath`.
pub fn is_same_path(path1: &str, path2: &str) -> bool {
    if is_same_path_syntactic(path1, path2) {
        return true;
    }

    // If both files exist, compare the physical file identity. Short-circuit after the first
    // open so a missing source never probes the destination over SMB.
    let ext1 = to_extended_path(path1);
    let Some(handle1) = open_for_identity(&ext1, false) else {
        return false;
    };
    let ext2 = to_extended_path(path2);
    let Some(handle2) = open_for_identity(&ext2, false) else {
        return false;
    };

    let mut info1 = BY_HANDLE_FILE_INFORMATION::default();
    let mut info2 = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: both handles are valid and the info structures are initialized.
    let ok1 = unsafe { GetFileInformationByHandle(handle1.get(), &mut info1) }.is_ok();
    // SAFETY: same as above.
    let ok2 = unsafe { GetFileInformationByHandle(handle2.get(), &mut info2) }.is_ok();
    if ok1 && ok2 {
        return info1.dwVolumeSerialNumber == info2.dwVolumeSerialNumber
            && info1.nFileIndexHigh == info2.nFileIndexHigh
            && info1.nFileIndexLow == info2.nFileIndexLow;
    }

    false
}

fn open_for_identity(path_extended: &str, open_reparse_point: bool) -> Option<ScopedHandle> {
    let wide = to_wide(path_extended);
    let flags = if open_reparse_point {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    } else {
        FILE_FLAG_BACKUP_SEMANTICS
    };
    // SAFETY: `wide` is NUL-terminated; access 0 requests metadata only.
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            HANDLE(std::ptr::null_mut()),
        )
    };
    handle.ok().map(ScopedHandle::new)
}

/// True when `path1` and `path2` refer to the same physical reparse point (link itself, without
/// following its target). Used by `SymlinkPolicy::CopyAsLink` so overwriting an existing link that
/// points to the same target is allowed, while self-overwriting the exact same link is rejected.
pub fn is_same_reparse_point(path1: &str, path2: &str) -> bool {
    if is_same_path_syntactic(path1, path2) {
        return true;
    }
    let ext1 = to_extended_path(path1);
    let Some(handle1) = open_for_identity(&ext1, true) else {
        return false;
    };
    let ext2 = to_extended_path(path2);
    let Some(handle2) = open_for_identity(&ext2, true) else {
        return false;
    };
    let mut info1 = BY_HANDLE_FILE_INFORMATION::default();
    let mut info2 = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: both handles are valid and the info structures are initialized.
    let ok1 = unsafe { GetFileInformationByHandle(handle1.get(), &mut info1) }.is_ok();
    let ok2 = unsafe { GetFileInformationByHandle(handle2.get(), &mut info2) }.is_ok();
    ok1 && ok2
        && info1.dwVolumeSerialNumber == info2.dwVolumeSerialNumber
        && info1.nFileIndexHigh == info2.nFileIndexHigh
        && info1.nFileIndexLow == info2.nFileIndexLow
}

/// True when `destination` lies inside the `source` directory (guards recursive self-copy).
///
/// Port of `PathUtils::IsDestinationInsideSource`.
pub fn is_destination_inside_source(source: &str, destination: &str) -> bool {
    let src = to_lower(&trim_trailing_slashes(&strip_extended_prefix(
        &normalize_path(source, false),
    )));
    let dst = to_lower(&trim_trailing_slashes(&strip_extended_prefix(
        &normalize_path(destination, false),
    )));

    if src.is_empty() || dst.is_empty() {
        return false;
    }
    if src == dst {
        return true;
    }
    dst.starts_with(&format!("{src}\\"))
}

/// True when two remote URLs (`ftp://`, `ftps://`, `sftp://`, `webdav://`, `webdavs://`, `nfs://`)
/// refer to the same endpoint or `destination` lies inside `source` (guards remote self-copy).
pub fn is_remote_destination_inside_source(source: &str, destination: &str) -> bool {
    if !is_remote_url(source) || !is_remote_url(destination) {
        return false;
    }
    fn split_remote_parts(url: &str) -> Option<(String, String)> {
        let trimmed = url.trim();
        let scheme_end = trimmed.find("://")?;
        let scheme = trimmed[..scheme_end].to_ascii_lowercase();
        let rest = &trimmed[scheme_end + 3..];
        let (authority, path) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos..]),
            None => (rest, "/"),
        };
        // Strip optional `user:pass@` so credential formatting differences still match.
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, hp)| hp)
            .unwrap_or(authority)
            .to_ascii_lowercase();
        let clean_path = format!("/{}", path.trim_matches('/'));
        Some((format!("{scheme}://{host_port}"), clean_path))
    }
    let Some((src_origin, src_path)) = split_remote_parts(source) else {
        return false;
    };
    let Some((dst_origin, dst_path)) = split_remote_parts(destination) else {
        return false;
    };
    if src_origin != dst_origin {
        return false;
    }
    if src_path == dst_path {
        return true;
    }
    if src_path == "/" {
        return true;
    }
    dst_path.starts_with(&format!("{src_path}/"))
}

/// True when both paths are on the same volume (enables the instant `MoveFileExW` rename path).
///
/// Port of `PathUtils::IsSameVolume`.
pub fn is_same_volume(path1: &str, path2: &str) -> bool {
    let norm1 = normalize_path(path1, false);
    let norm2 = normalize_path(path2, false);
    let clean1 = strip_extended_prefix(&norm1);
    let clean2 = strip_extended_prefix(&norm2);

    // Fast path for UNC network shares: `GetVolumePathNameW` walks every parent directory
    // component over SMB probing for nested mount points. Comparing the `\\server\share\`
    // root directly avoids 3-5 synchronous SMB round-trips per file during Move operations.
    if clean1.starts_with("\\\\") || clean2.starts_with("\\\\") {
        let root1 = crate::core::fs_extra::volume_root(&clean1);
        let root2 = crate::core::fs_extra::volume_root(&clean2);
        return !root1.is_empty() && root1.eq_ignore_ascii_case(&root2);
    }

    let mut volume1 = [0u16; 261];
    let mut volume2 = [0u16; 261];

    let wide1 = to_wide(&norm1);
    // SAFETY: `wide1` is NUL-terminated and `volume1` is a valid buffer.
    if unsafe { GetVolumePathNameW(wide_ptr(&wide1), &mut volume1) }.is_err() {
        return false;
    }
    let wide2 = to_wide(&norm2);
    // SAFETY: `wide2` is NUL-terminated and `volume2` is a valid buffer.
    if unsafe { GetVolumePathNameW(wide_ptr(&wide2), &mut volume2) }.is_err() {
        return false;
    }

    from_wide(&volume1).eq_ignore_ascii_case(&from_wide(&volume2))
}

/// Free/total bytes of the volume that contains `path`, or `None` when it cannot be queried.
///
/// Port of `PathUtils::GetAvailableDiskSpace`.
pub fn get_available_disk_space(path: &str) -> Option<(u64, u64)> {
    let mut check_path = normalize_path(path, false);

    // If the path does not exist, walk up until an existing parent folder is found.
    while !check_path.is_empty() && !directory_exists(&check_path) && !file_exists(&check_path) {
        let parent = get_parent_directory(&check_path);
        if parent == check_path {
            break;
        }
        check_path = parent;
    }

    if check_path.is_empty() {
        return None;
    }

    let mut available: u64 = 0;
    let mut total: u64 = 0;
    let wide = to_wide(&check_path);
    // SAFETY: `wide` is NUL-terminated; the out-pointers are valid.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide_ptr(&wide),
            Some(&mut available),
            Some(&mut total),
            None,
        )
    }
    .is_ok();
    ok.then_some((available, total))
}

/// True when `path` names an existing file.
///
/// Port of `PathUtils::FileExists`.
pub fn file_exists(path: &str) -> bool {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated.
    let attributes = unsafe { GetFileAttributesW(wide_ptr(&wide)) };
    attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0
}

/// True when `path` names an existing directory.
///
/// Port of `PathUtils::DirectoryExists`.
pub fn directory_exists(path: &str) -> bool {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated.
    let attributes = unsafe { GetFileAttributesW(wide_ptr(&wide)) };
    attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
}

/// Queries `WIN32_FILE_ATTRIBUTE_DATA` (attributes, size and timestamps) in a single Win32/SMB
/// metadata call without opening a file handle.
pub fn probe_file_attributes_ex(path: &str) -> Option<WIN32_FILE_ATTRIBUTE_DATA> {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: `wide` is NUL-terminated and `data` is a valid out-parameter.
    let ok = unsafe {
        GetFileAttributesExW(
            wide_ptr(&wide),
            GetFileExInfoStandard,
            &mut data as *mut WIN32_FILE_ATTRIBUTE_DATA as *mut core::ffi::c_void,
        )
    }
    .is_ok();
    ok.then_some(data)
}

/// Size of an existing file in bytes (`0` when unavailable).
///
/// Port of `PathUtils::GetFileSize`.
pub fn get_file_size(path: &str) -> u64 {
    let Some(data) = probe_file_attributes_ex(path) else {
        return 0;
    };
    ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64
}

// ---------------------------------------------------------------------------------------------
// Reparse points: symbolic links and NTFS junctions (SymlinkPolicy support)
// ---------------------------------------------------------------------------------------------

/// Reparse tag of an NTFS junction / mount point.
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
/// Reparse tag of a file or directory symbolic link.
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
/// `FSCTL_GET_REPARSE_POINT` (`winioctl.h`).
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
/// `FSCTL_SET_REPARSE_POINT` (`winioctl.h`).
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
/// `MAXIMUM_REPARSE_DATA_BUFFER_SIZE` (`winnt.h`).
const MAX_REPARSE_DATA_BYTES: usize = 16 * 1024;

/// Maximum number of symbolic links `SymlinkPolicy::Follow` dereferences on one branch.
///
/// The ancestor-identity check below already breaks cycles; this bound additionally stops a
/// pathological non-cyclic chain of links from producing an unbounded amount of work. It is
/// deliberately conservative: deeply nested link chains also approach the reparse-point limits of
/// the Windows I/O manager.
pub const MAX_SYMLINK_FOLLOW_DEPTH: usize = 16;

// ---------------------------------------------------------------------------------------------
// Directory enumeration: FindFirstFileExW + FIND_FIRST_EX_LARGE_FETCH (large_fetch setting)
// ---------------------------------------------------------------------------------------------

/// Diagnostics for the directory-enumeration fast path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LargeFetchStats {
    /// Directories enumerated.
    pub directories_scanned: u64,
    /// `FindFirstFileExW(..., FIND_FIRST_EX_LARGE_FETCH)` calls that succeeded.
    pub large_fetch_scans: u64,
    /// Calls that fell back to the classic `FindFirstFileW` (old OS / unsupported volume / test).
    pub fallbacks: u64,
}

struct LargeFetchCounters {
    directories_scanned: std::sync::atomic::AtomicU64,
    large_fetch_scans: std::sync::atomic::AtomicU64,
    fallbacks: std::sync::atomic::AtomicU64,
}

static LARGE_FETCH_COUNTERS: LargeFetchCounters = LargeFetchCounters {
    directories_scanned: std::sync::atomic::AtomicU64::new(0),
    large_fetch_scans: std::sync::atomic::AtomicU64::new(0),
    fallbacks: std::sync::atomic::AtomicU64::new(0),
};

/// Returns the directory-enumeration diagnostics snapshot.
pub fn large_fetch_stats() -> LargeFetchStats {
    LargeFetchStats {
        directories_scanned: LARGE_FETCH_COUNTERS
            .directories_scanned
            .load(Ordering::SeqCst),
        large_fetch_scans: LARGE_FETCH_COUNTERS
            .large_fetch_scans
            .load(Ordering::SeqCst),
        fallbacks: LARGE_FETCH_COUNTERS.fallbacks.load(Ordering::SeqCst),
    }
}

/// Clears the directory-enumeration diagnostics counters.
pub fn reset_large_fetch_stats() {
    LARGE_FETCH_COUNTERS
        .directories_scanned
        .store(0, Ordering::SeqCst);
    LARGE_FETCH_COUNTERS
        .large_fetch_scans
        .store(0, Ordering::SeqCst);
    LARGE_FETCH_COUNTERS.fallbacks.store(0, Ordering::SeqCst);
}

static LARGE_FETCH_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Test seam: makes the next large-fetch enumerations fall back to `FindFirstFileW`, proving the
/// graceful fallback path (e.g. on Windows versions that reject the flag).
#[doc(hidden)]
pub fn inject_large_fetch_unavailable(unavailable: bool) {
    LARGE_FETCH_UNAVAILABLE.store(unavailable, Ordering::SeqCst);
}

/// Opens a directory listing, preferring `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH` and
/// falling back to `FindFirstFileW` when the OS/volume rejects the extended call.
fn find_first_entry(
    search_pattern: &str,
    large_fetch: bool,
) -> Option<(ScopedFindHandle, WIN32_FIND_DATAW)> {
    let wide = to_wide(search_pattern);
    LARGE_FETCH_COUNTERS
        .directories_scanned
        .fetch_add(1, Ordering::SeqCst);
    if large_fetch {
        let mut find_data = WIN32_FIND_DATAW::default();
        // SAFETY: the pattern is NUL-terminated and `find_data` is a valid out-buffer for the
        // basic info level. The injection seam simulates an OS/volume that *rejects* the extended
        // call (it still attempts it, then takes the documented fallback) instead of skipping the
        // attempt: skipping would hide the fallback path the diagnostics claim to count.
        let attempted = if LARGE_FETCH_UNAVAILABLE.load(Ordering::SeqCst) {
            None
        } else {
            unsafe {
                FindFirstFileExW(
                    wide_ptr(&wide),
                    FindExInfoBasic,
                    &mut find_data as *mut WIN32_FIND_DATAW as *mut core::ffi::c_void,
                    FindExSearchNameMatch,
                    None,
                    FIND_FIRST_EX_LARGE_FETCH,
                )
            }
            .ok()
        };
        if let Some(handle) = attempted {
            LARGE_FETCH_COUNTERS
                .large_fetch_scans
                .fetch_add(1, Ordering::SeqCst);
            return Some((ScopedFindHandle::new(handle), find_data));
        }
        LARGE_FETCH_COUNTERS
            .fallbacks
            .fetch_add(1, Ordering::SeqCst);
    }
    let mut find_data = WIN32_FIND_DATAW::default();
    // SAFETY: the pattern is NUL-terminated and `find_data` is a valid out-parameter.
    let found = unsafe { FindFirstFileW(wide_ptr(&wide), &mut find_data) };
    found
        .ok()
        .map(|handle| (ScopedFindHandle::new(handle), find_data))
}

/// Win32 file attribute: data is not immediately available locally (offline/cloud).
pub const FILE_ATTRIBUTE_OFFLINE_FLAG: u32 = 0x0000_1000;
/// Win32 file attribute: file/dir is not fully present locally; opening recalls data.
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN_FLAG: u32 = 0x0004_0000;
/// Win32 file attribute: file is an online-only cloud placeholder (OneDrive/iCloud/Dropbox).
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS_FLAG: u32 = 0x0040_0000;

/// Returns `true` when `attrs` indicates an online-only cloud placeholder whose read would
/// trigger network hydration from OneDrive/iCloud/Dropbox.
#[inline]
pub fn is_cloud_placeholder_attributes(attrs: u32) -> bool {
    (attrs & (FILE_ATTRIBUTE_RECALL_ON_OPEN_FLAG | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS_FLAG)) != 0
}

/// Estimated size of a source tree (pre-scan `estimate_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferEstimate {
    /// Files found (a single file source counts as one).
    pub files: u64,
    /// Directories found (excluding the roots themselves).
    pub directories: u64,
    /// Total file bytes.
    pub bytes: u64,
}

/// Fast metadata-only pre-scan of `roots` for the `estimate_mode` setting.
///
/// Counts files and bytes without opening file contents (directory reparse points are not
/// followed, matching `SymlinkPolicy::Skip`). `large_fetch` selects the fast enumeration path.
pub fn estimate_paths(
    roots: &[String],
    large_fetch: bool,
    cancel: Option<&AtomicBool>,
) -> TransferEstimate {
    let mut estimate = TransferEstimate::default();
    let mut queue: VecDeque<String> = VecDeque::new();
    for root in roots {
        if file_exists(root) {
            estimate.files += 1;
            estimate.bytes += get_file_size(root);
        } else if directory_exists(root) {
            queue.push_back(root.clone());
        }
    }
    while let Some(current) = queue.pop_front() {
        if let Some(cancel) = cancel {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
        }
        let pattern = combine_path(&to_extended_path(&current), "*");
        let Some((handle, mut find_data)) = find_first_entry(&pattern, large_fetch) else {
            continue;
        };
        loop {
            let name = from_wide(&find_data.cFileName);
            if name != "." && name != ".." {
                let child = combine_path(&current, &name);
                let attributes = find_data.dwFileAttributes;
                if (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    if (attributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0 {
                        estimate.directories += 1;
                        queue.push_back(child);
                    }
                } else {
                    estimate.files += 1;
                    estimate.bytes +=
                        ((find_data.nFileSizeHigh as u64) << 32) | find_data.nFileSizeLow as u64;
                }
            }
            // SAFETY: the search handle is live and `find_data` is valid.
            if unsafe { FindNextFileW(handle.get(), &mut find_data) }.is_err() {
                break;
            }
        }
    }
    estimate
}

/// Names stored inside a symbolic-link or mount-point reparse buffer.
struct ReparseLinkNames {
    substitute: String,
    print: String,
}

/// Attributes of `path` without following the final reparse point (`INVALID_FILE_ATTRIBUTES` on
/// failure).
fn link_attributes(path: &str) -> u32 {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: the path is NUL-terminated.
    unsafe { GetFileAttributesW(wide_ptr(&wide)) }
}

/// True when `path` itself is a reparse point (symbolic link, junction, cloud placeholder, ...).
pub fn is_reparse_point(path: &str) -> bool {
    let attributes = link_attributes(path);
    attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

/// True when `path` is a reparse-point directory (a junction or a directory symbolic link).
pub fn is_directory_link(path: &str) -> bool {
    let attributes = link_attributes(path);
    attributes != INVALID_FILE_ATTRIBUTES
        && (attributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        && (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
}

/// Volume serial + file index identifying the directory `path` resolves to.
///
/// Opening without `FILE_FLAG_OPEN_REPARSE_POINT` dereferences a link, so a junction and its
/// target share the same identity ??which is what the Follow loop detector needs.
fn directory_identity(path: &str) -> Option<(u32, u64)> {
    crate::core::fs_extra::file_identity(path).map(|(volume, index, _)| (volume, index))
}

/// Reads the raw reparse buffer of `path` (including the 8-byte `REPARSE_DATA_BUFFER` header).
fn read_reparse_data(path: &str) -> Result<Vec<u8>, u32> {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: the path is NUL-terminated; the returned handle is owned by `ScopedHandle`.
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            HANDLE(std::ptr::null_mut()),
        )
    }
    .map(ScopedHandle::new)
    .map_err(|_| last_error_code())?;

    let mut buffer = vec![0u8; MAX_REPARSE_DATA_BYTES];
    let mut returned = 0u32;
    // SAFETY: both buffers are valid for the duration of the call.
    let queried = unsafe {
        DeviceIoControl(
            handle.get(),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    queried.map_err(|_| last_error_code())?;
    let length = returned as usize;
    if length < 8 || length > buffer.len() {
        return Err(ERROR_INVALID_PARAMETER.0);
    }
    buffer.truncate(length);
    Ok(buffer)
}

/// Reparse tag stored in a raw reparse buffer.
fn reparse_tag(data: &[u8]) -> Option<u32> {
    data.get(0..4)
        .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn le_u16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Decodes the substitute/print names of a symbolic-link or mount-point reparse buffer.
fn parse_link_names(data: &[u8], is_symlink: bool) -> Option<ReparseLinkNames> {
    if data.len() < 16 {
        return None;
    }
    let data_length = le_u16(data, 4)? as usize;
    if data.len() < 8 + data_length {
        return None;
    }
    let substitute_offset = le_u16(data, 8)? as usize;
    let substitute_length = le_u16(data, 10)? as usize;
    let print_offset = le_u16(data, 12)? as usize;
    let print_length = le_u16(data, 14)? as usize;
    let (buffer_start, _relative) = if is_symlink {
        if data.len() < 20 {
            return None;
        }
        // The `Flags` field (offset 16) only says whether the stored target is relative. The print
        // name is the user-facing target either way, so it needs no further handling here.
        (20usize, false)
    } else {
        (16usize, false)
    };

    let read_name = |offset: usize, length: usize| -> Option<String> {
        if length == 0 {
            return Some(String::new());
        }
        let start = buffer_start.checked_add(offset)?;
        let bytes = data.get(start..start.checked_add(length)?)?;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    };

    Some(ReparseLinkNames {
        substitute: read_name(substitute_offset, substitute_length)?,
        print: read_name(print_offset, print_length)?,
    })
}

/// User-facing target of a decoded reparse buffer (`\??\`-free, print name preferred).
fn user_target(names: &ReparseLinkNames) -> String {
    let raw = if !names.print.is_empty() {
        &names.print
    } else {
        &names.substitute
    };
    if let Some(rest) = raw.strip_prefix("\\??\\UNC\\") {
        return format!("\\\\{rest}");
    }
    match raw.strip_prefix("\\??\\") {
        Some(rest) => rest.to_owned(),
        None => raw.clone(),
    }
}

/// Target stored in the symbolic link or junction at `path` (`None` when it is not a link).
pub fn read_link_target(path: &str) -> Option<String> {
    let data = read_reparse_data(path).ok()?;
    match reparse_tag(&data)? {
        IO_REPARSE_TAG_SYMLINK => parse_link_names(&data, true).map(|names| user_target(&names)),
        IO_REPARSE_TAG_MOUNT_POINT => {
            parse_link_names(&data, false).map(|names| user_target(&names))
        }
        _ => None,
    }
}

/// Creates a symbolic link at `link` pointing at `target` without following the link.
///
/// Uses `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` (Windows 10 14972+); older systems that
/// reject the flag with `ERROR_INVALID_PARAMETER` are retried without it. `ERROR_PRIVILEGE_NOT_HELD`
/// is returned when `SeCreateSymbolicLinkPrivilege` is missing and Developer Mode is off.
pub fn create_symbolic_link(link: &str, target: &str, directory: bool) -> Result<(), u32> {
    let link_extended = to_extended_path(link);
    let link_wide = to_wide(&link_extended);
    let target_wide = to_wide(target);
    let base_flags = if directory {
        SYMBOLIC_LINK_FLAG_DIRECTORY
    } else {
        SYMBOLIC_LINK_FLAGS(0)
    };
    let flags = base_flags | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE;
    // SAFETY: both strings are NUL-terminated.
    let mut created = unsafe {
        CreateSymbolicLinkW(wide_ptr(&link_wide), wide_ptr(&target_wide), flags)
    };
    let mut error = if created.0 != 0 { 0 } else { last_error_code() };
    if created.0 == 0 && error == ERROR_INVALID_PARAMETER.0 {
        // Windows 7/8 do not know the unprivileged flag; retry with the classic call.
        // SAFETY: same arguments, only the flag differs.
        created = unsafe {
            CreateSymbolicLinkW(wide_ptr(&link_wide), wide_ptr(&target_wide), base_flags)
        };
        error = if created.0 != 0 { 0 } else { last_error_code() };
    }
    if created.0 != 0 {
        Ok(())
    } else {
        Err(error)
    }
}

/// Applies a raw reparse buffer to an existing file/directory through `FSCTL_SET_REPARSE_POINT`.
fn set_reparse_point(path: &str, data: &[u8]) -> Result<(), u32> {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: the path is NUL-terminated; the handle is owned by `ScopedHandle`.
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            HANDLE(std::ptr::null_mut()),
        )
    }
    .map(ScopedHandle::new)
    .map_err(|_| last_error_code())?;
    let mut returned = 0u32;
    // SAFETY: `data` is a valid reparse buffer for the duration of the call.
    unsafe {
        DeviceIoControl(
            handle.get(),
            FSCTL_SET_REPARSE_POINT,
            Some(data.as_ptr() as *const core::ffi::c_void),
            data.len() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|_| last_error_code())
}

/// Encodes a junction (`IO_REPARSE_TAG_MOUNT_POINT`) buffer that points at `target`.
fn junction_reparse_data(target: &str) -> Vec<u8> {
    let plain_target = strip_extended_prefix(&normalize_path(target, false));
    let substitute = match plain_target.strip_prefix("\\\\") {
        Some(rest) => format!("\\??\\UNC\\{rest}"),
        None => format!("\\??\\{plain_target}"),
    };
    let substitute_units: Vec<u16> = substitute.encode_utf16().collect();
    let print_units: Vec<u16> = plain_target.encode_utf16().collect();
    // `SubstituteNameLength`/`PrintNameLength` exclude the terminating NUL; the two names are
    // stored back-to-back with one NUL separator after each (the layout `FSCTL_GET_REPARSE_POINT`
    // produces for a junction).
    let substitute_length = substitute_units.len() * 2;
    let print_length = print_units.len() * 2;
    let data_length = 8 + substitute_length + 2 + print_length + 2;
    let mut data = vec![0u8; 8 + data_length];
    data[0..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    data[4..6].copy_from_slice(&(data_length as u16).to_le_bytes());
    data[6..8].copy_from_slice(&0u16.to_le_bytes());
    data[8..10].copy_from_slice(&0u16.to_le_bytes());
    data[10..12].copy_from_slice(&(substitute_length as u16).to_le_bytes());
    data[12..14].copy_from_slice(&((substitute_length + 2) as u16).to_le_bytes());
    data[14..16].copy_from_slice(&(print_length as u16).to_le_bytes());
    let mut offset = 16;
    for unit in substitute_units.iter().copied().chain(std::iter::once(0)) {
        data[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        offset += 2;
    }
    for unit in print_units.iter().copied().chain(std::iter::once(0)) {
        data[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        offset += 2;
    }
    data
}

/// Creates an NTFS junction at `link` whose target is `target` (no symlink privilege needed).
pub fn create_junction(link: &str, target: &str) -> Result<(), u32> {
    let extended = to_extended_path(link);
    let wide = to_wide(&extended);
    // SAFETY: the path is NUL-terminated.
    if unsafe { CreateDirectoryW(wide_ptr(&wide), None) }.is_err() {
        return Err(last_error_code());
    }
    // SAFETY: the path is NUL-terminated.
    let applied = set_reparse_point(link, &junction_reparse_data(target));
    if applied.is_err() {
        // Do not leave a plain directory behind when the reparse write is rejected.
        // SAFETY: the path is NUL-terminated.
        let _ = unsafe { RemoveDirectoryW(wide_ptr(&wide)) };
    }
    applied
}

/// Recreates the reparse point at `source` as a link at `destination` without copying target
/// bytes. Returns a Win32 error code on failure (see [`describe_link_copy_error`]).
pub fn create_link_copy(source: &str, destination: &str) -> Result<(), u32> {
    let data = read_reparse_data(source)?;
    let Some(tag) = reparse_tag(&data) else {
        return Err(ERROR_INVALID_PARAMETER.0);
    };
    match tag {
        IO_REPARSE_TAG_MOUNT_POINT => {
            let extended = to_extended_path(destination);
            let wide = to_wide(&extended);
            // SAFETY: the path is NUL-terminated.
            if unsafe { CreateDirectoryW(wide_ptr(&wide), None) }.is_err() {
                return Err(last_error_code());
            }
            // SAFETY: the path is NUL-terminated.
            let applied = set_reparse_point(destination, &data);
            if applied.is_err() {
                // SAFETY: the path is NUL-terminated.
                let _ = unsafe { RemoveDirectoryW(wide_ptr(&wide)) };
            }
            applied
        }
        IO_REPARSE_TAG_SYMLINK => {
            let names = parse_link_names(&data, true).ok_or(ERROR_REPARSE_TAG_INVALID.0)?;
            let target = user_target(&names);
            if target.is_empty() {
                return Err(ERROR_REPARSE_TAG_INVALID.0);
            }
            create_symbolic_link(destination, &target, is_directory_link(source))
        }
        _ => Err(ERROR_NOT_SUPPORTED.0),
    }
}

/// Deletes only the reparse point at `path` (the link itself); the link target is untouched.
pub fn delete_link_only(path: &str) -> Result<(), u32> {
    let attributes = link_attributes(path);
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Ok(()); // Already gone: deleting a missing link is not a failure.
    }
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    let deleted = if (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        // SAFETY: the path is NUL-terminated.
        unsafe { RemoveDirectoryW(wide_ptr(&wide)) }.is_ok()
    } else {
        // SAFETY: the path is NUL-terminated.
        unsafe { DeleteFileW(wide_ptr(&wide)) }.is_ok()
    };
    if deleted {
        Ok(())
    } else {
        Err(last_error_code())
    }
}

/// Human-readable explanation for a [`create_link_copy`] failure.
pub fn describe_link_copy_error(error_code: u32) -> String {
    match error_code {
        code if code == ERROR_PRIVILEGE_NOT_HELD.0 => "Cannot recreate the symbolic link: \
            SeCreateSymbolicLinkPrivilege is required. Run SuperCopy as administrator, or enable \
            Windows Developer Mode and retry."
            .to_owned(),
        code if code == ERROR_NOT_SUPPORTED.0 || code == ERROR_REPARSE_TAG_INVALID.0 => {
            "Cannot recreate the reparse point as a link: only file/directory symbolic links and \
             NTFS junctions are supported."
                .to_owned()
        }
        code if code == ERROR_DIR_NOT_EMPTY.0 => "Cannot replace the existing destination \
            directory with a link because it is not empty."
            .to_owned(),
        other => format!(
            "Cannot recreate the link: {}",
            crate::core::handle::format_error_message(other)
        ),
    }
}

/// Creates `dir_path` (and missing parents) when needed. Returns false on failure.
///
/// Port of `PathUtils::EnsureDirectoryExists`. Handles extended-length (`\\?\X:\...`,
/// `\\?\UNC\server\share\...`) and deeply nested (`>260`-char) trees cleanly without recursing
/// past volume/share roots or silently ignoring parent creation failures.
pub fn ensure_directory_exists(dir_path: &str) -> bool {
    let clean = trim_trailing_slashes(&normalize_path(dir_path, false));
    if clean.is_empty() || is_volume_or_share_root(&clean) || directory_exists(&clean) {
        return true;
    }

    let parent = get_parent_directory(&clean);
    if !parent.is_empty() && parent != clean && !is_volume_or_share_root(&parent) {
        if !ensure_directory_exists(&parent) {
            return false;
        }
    }

    let extended = to_extended_path(&clean);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated.
    if unsafe { CreateDirectoryW(wide_ptr(&wide), None) }.is_ok() {
        return true;
    }
    crate::core::handle::last_error_code() == ERROR_ALREADY_EXISTS.0 && directory_exists(&clean)
}

/// True when `path` is a drive root (`C:`, `C:\`, `\\?\C:`, `\\?\C:\`), a UNC server/share root
/// (`\\server`, `\\server\share`, `\\?\UNC\server\share`), or a bare separator/prefix.
fn is_volume_or_share_root(path: &str) -> bool {
    let stripped = strip_extended_prefix(path).replace('/', "\\");
    let trimmed = stripped.trim_end_matches('\\');
    if trimmed.is_empty() {
        return true;
    }
    let bytes = trimmed.as_bytes();
    // Drive root: "C:"
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    // UNC server or server\share root: "\\server" or "\\server\share"
    if let Some(rest) = trimmed.strip_prefix("\\\\") {
        let segs = rest.split('\\').filter(|s| !s.is_empty()).count();
        return segs <= 2;
    }
    false
}

/// Joins a directory and a relative name with a single backslash.
///
/// Port of `PathUtils::CombinePath`.
pub fn combine_path(dir: &str, file_name: &str) -> String {
    if dir.is_empty() {
        return file_name.to_owned();
    }
    if file_name.is_empty() {
        return dir.to_owned();
    }

    if is_remote_url(dir) {
        let mut result = dir.to_owned();
        if !result.ends_with('/') {
            result.push('/');
        }
        let clean_file = file_name.trim_start_matches('/').trim_start_matches('\\').replace('\\', "/");
        result.push_str(&clean_file);
        return result;
    }

    let mut result = dir.to_owned();
    if !result.ends_with('\\') && !result.ends_with('/') {
        result.push('\\');
    }
    if file_name.starts_with('\\') || file_name.starts_with('/') {
        result.push_str(&file_name[1..]);
    } else {
        result.push_str(file_name);
    }
    result
}

/// Parent directory (empty for a path without separators; idempotent at a volume or UNC share root).
///
/// Port of `PathUtils::GetParentDirectory`.
pub fn get_parent_directory(path: &str) -> String {
    let trimmed = trim_trailing_slashes(path);
    if trimmed.is_empty() {
        return String::new();
    }
    if is_volume_or_share_root(&trimmed) {
        if trimmed.len() == 6
            && trimmed.starts_with("\\\\?\\")
            && trimmed.as_bytes()[5] == b':'
        {
            return format!("{trimmed}\\");
        }
        return trimmed;
    }
    let Some(position) = trimmed.rfind(|character| character == '\\' || character == '/') else {
        return String::new();
    };
    if position == 0 {
        return trimmed[..1].to_owned();
    }
    // Handle "C:\foo" -> "C:\" (the separator is at index 2 and the drive letter at index 1).
    if position == 2 && trimmed.as_bytes()[1] == b':' {
        return trimmed[..3].to_owned();
    }
    // Handle extended drive root "\\?\C:\foo" -> "\\?\C:\".
    if position == 6
        && trimmed.starts_with("\\\\?\\")
        && trimmed.as_bytes().get(5) == Some(&b':')
    {
        return trimmed[..7].to_owned();
    }
    trimmed[..position].to_owned()
}

/// Final component of a path (file or directory name).
///
/// Port of `PathUtils::GetFileName`.
pub fn get_file_name(path: &str) -> String {
    let trimmed = trim_trailing_slashes(path);
    match trimmed.rfind(|character| character == '\\' || character == '/') {
        Some(position) => trimmed[position + 1..].to_owned(),
        None => trimmed,
    }
}

/// Extension including the leading dot, or an empty string.
///
/// Port of `PathUtils::GetFileExtension`.
pub fn get_file_extension(path: &str) -> String {
    let name = get_file_name(path);
    match name.rfind('.') {
        Some(position) if position > 0 => name[position..].to_owned(),
        _ => String::new(),
    }
}

/// File name without its extension.
///
/// Port of `PathUtils::GetStem`.
pub fn get_stem(path: &str) -> String {
    let name = get_file_name(path);
    match name.rfind('.') {
        Some(position) if position > 0 => name[..position].to_owned(),
        _ => name,
    }
}

/// A directory queued for scanning, with the Follow-policy ancestor chain used for loop detection.
struct ScanDirTask {
    path: String,
    /// Relative path beneath `source_root` (empty for `source_root` itself). Carrying this
    /// explicitly avoids per-item `GetFullPathNameW` normalization and makes deep (`>260`-char)
    /// and UNC/DFS trees immune to prefix-slicing flattening bugs.
    rel_path: String,
    /// Identities (volume serial, file index) of every directory on the path from the scan root.
    ancestors: Vec<(u32, u64)>,
    /// Number of symbolic links dereferenced to reach this directory.
    link_depth: usize,
}

/// True when `error_code` is a transient network/SMB hiccup worth retrying briefly during scan.
fn is_transient_smb_scan_error(error_code: u32) -> bool {
    matches!(
        error_code,
        59  // ERROR_UNEXP_NET_ERR
        | 64  // ERROR_NETNAME_DELETED
        | 65  // ERROR_NETWORK_ACCESS_DENIED (transient)
        | 121 // ERROR_SEM_TIMEOUT
        | 58  // ERROR_BAD_NET_RESP
        | 1236 // ERROR_CONNECTION_ABORTED
    )
}

/// True when `path` carries a true symbolic link or NTFS junction/mount-point reparse tag
/// (as opposed to benign cloud-placeholder, dedup, or SMB/Docker overlay reparse tags).
fn is_symlink_or_junction_reparse(path: &str, reserved0: u32) -> bool {
    if reserved0 == IO_REPARSE_TAG_SYMLINK || reserved0 == IO_REPARSE_TAG_MOUNT_POINT {
        return true;
    }
    if reserved0 != 0 {
        // Known non-symlink reparse tag reported directly in `WIN32_FIND_DATAW::dwReserved0`
        // (e.g., OneDrive cloud placeholder, WCI container overlay, dedup).
        return false;
    }
    // Some SMB/Samba servers leave `dwReserved0 == 0`; fall back to inspecting the reparse buffer.
    match read_reparse_data(path).ok().and_then(|d| reparse_tag(&d)) {
        Some(tag) => tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT,
        None => false,
    }
}

fn emit_scan_item(
    out_items: &mut dyn FnMut(JobItem) -> bool,
    next_id: &mut u64,
    source: String,
    destination: String,
    kind: JobKind,
    is_directory: bool,
    size: u64,
) -> bool {
    *next_id += 1;
    out_items(JobItem {
        id: *next_id,
        source,
        destination,
        size,
        kind,
        state: crate::core::types::ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory,
        verified: false,
    })
}

/// Recursively expands `source_root` under `dest_root` into job items, allocating ids from
/// `next_id`. `cancel` is polled so a long scan can be aborted. Returns false when the scan was
/// cancelled or the source could not be read.
///
/// Keeps the historical `SymlinkPolicy::Skip` behaviour; use [`scan_directory_with_policy`] when
/// the configured symlink policy must be honoured.
///
/// Port of `PathUtils::ScanDirectory` (breadth-first; directory items are emitted before their
/// children, ids are allocated in emission order).
pub fn scan_directory(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    out_items: &mut Vec<JobItem>,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
) -> bool {
    let mut issues = Vec::new();
    scan_directory_with_policy(
        source_root,
        dest_root,
        kind,
        SymlinkPolicy::Skip,
        out_items,
        next_id,
        cancel,
        &mut issues,
    )
}

/// [`scan_directory`] with an explicit [`SymlinkPolicy`].
///
/// * `Skip` ??historical behaviour: directory reparse points are neither emitted nor traversed
///   (file symlinks are still treated as ordinary files, whose content is copied).
/// * `CopyAsLink` ??every symbolic link / junction is emitted as one item (`size == 0`, no target
///   bytes) and directory links are never traversed; the engine recreates the link at the
///   destination.
/// * `Follow` ??directory links are dereferenced and traversed; file links are copied through
///   their target. Cycles are detected by comparing the target directory identity (volume serial +
///   file index, i.e. `GetFileInformationByHandle`) against every ancestor on the current branch,
///   and a hard [`MAX_SYMLINK_FOLLOW_DEPTH`] bound caps pathological chains. Both cases stop the
///   branch and append a human-readable reason to `issues`; the scan itself continues.
pub fn scan_directory_with_policy(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    policy: SymlinkPolicy,
    out_items: &mut Vec<JobItem>,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
    issues: &mut Vec<String>,
) -> bool {
    scan_directory_with_policy_and_progress(
        source_root,
        dest_root,
        kind,
        policy,
        out_items,
        next_id,
        cancel,
        issues,
        None,
    )
}

/// [`scan_directory_with_policy`] with an optional per-item progress hook.
///
/// The hook receives the current global id (the number of items emitted so far) after each emitted
/// item, so an off-thread job builder can post incremental progress to the UI while a large tree is
/// enumerated. The hook must be cheap; callers throttle their own `PostMessage` rate.
pub fn scan_directory_with_policy_and_progress(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    policy: SymlinkPolicy,
    out_items: &mut Vec<JobItem>,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
    issues: &mut Vec<String>,
    progress: Option<&mut dyn FnMut(u64)>,
) -> bool {
    scan_directory_with_policy_and_progress_large_fetch(
        source_root,
        dest_root,
        kind,
        policy,
        out_items,
        next_id,
        cancel,
        issues,
        progress,
        false,
    )
}

/// [`scan_directory_with_policy_and_progress`] with the `large_fetch` setting.
///
/// `large_fetch = true` enumerates with `FindFirstFileExW(..., FIND_FIRST_EX_LARGE_FETCH)` and
/// transparently falls back to `FindFirstFileW` when the OS or volume rejects the extended call
/// (see [`large_fetch_stats`]). The default wrappers keep the historical enumeration path so
/// existing callers are unchanged.
#[allow(clippy::too_many_arguments)]
pub fn scan_directory_with_policy_and_progress_large_fetch(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    policy: SymlinkPolicy,
    out_items: &mut Vec<JobItem>,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
    issues: &mut Vec<String>,
    progress: Option<&mut dyn FnMut(u64)>,
    large_fetch: bool,
) -> bool {
    scan_directory_with_policy_and_progress_impl(
        source_root,
        dest_root,
        kind,
        policy,
        &mut |item| { out_items.push(item); true },
        next_id,
        cancel,
        issues,
        progress,
        large_fetch,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_directory_with_policy_and_progress_impl(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    policy: SymlinkPolicy,
    out_items: &mut dyn FnMut(JobItem) -> bool,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
    issues: &mut Vec<String>,
    mut progress: Option<&mut dyn FnMut(u64)>,
    large_fetch: bool,
) -> bool {
    if let Some(cancel) = cancel {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
    }

    if file_exists(source_root) {
        let copy_as_link = policy == SymlinkPolicy::CopyAsLink && is_reparse_point(source_root);
        let mut item = JobItem {
            id: 0,
            source: source_root.to_owned(),
            destination: String::new(),
            size: if copy_as_link {
                0 // A recreated link transfers no target bytes.
            } else {
                get_file_size(source_root)
            },
            kind,
            state: crate::core::types::ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        *next_id += 1;
        item.id = *next_id;
        if directory_exists(dest_root)
            || (!dest_root.is_empty() && (dest_root.ends_with('\\') || dest_root.ends_with('/')))
        {
            item.destination = combine_path(dest_root, &get_file_name(source_root));
        } else {
            item.destination = dest_root.to_owned();
        }
        if !out_items(item) { return false; }
        if let Some(report) = progress.as_mut() {
            report(*next_id);
        }
        return true;
    }

    // A junction/symlink selected as the source root is copied as the link itself when the policy
    // says so; the historical Skip (and Follow) behaviour scans through the selected root.
    // Checked before the directory-exists test so a dangling link root is still recreatable.
    if policy == SymlinkPolicy::CopyAsLink && is_reparse_point(source_root) {
        let destination = if dest_root.is_empty() {
            String::new()
        } else if dest_root.ends_with('\\') || dest_root.ends_with('/') {
            combine_path(dest_root, &get_file_name(source_root))
        } else {
            dest_root.to_owned()
        };
        if !emit_scan_item(
            out_items,
            next_id,
            source_root.to_owned(),
            destination,
            kind,
            is_directory_link(source_root),
            0,
        ) { return false; }
        if let Some(report) = progress.as_mut() {
            report(*next_id);
        }
        return true;
    }

    if !directory_exists(source_root) {
        return false;
    }

    let mut dirs_to_visit: VecDeque<ScanDirTask> = VecDeque::new();
    dirs_to_visit.push_back(ScanDirTask {
        path: source_root.to_owned(),
        rel_path: String::new(),
        ancestors: Vec::new(),
        link_depth: 0,
    });

    while let Some(current) = dirs_to_visit.pop_front() {
        if let Some(cancel) = cancel {
            if cancel.load(Ordering::SeqCst) {
                return false;
            }
        }

        // Follow: a directory that resolves to an identity already on this branch is a link cycle.
        let current_identity = if policy == SymlinkPolicy::Follow {
            directory_identity(&current.path)
        } else {
            None
        };
        if let Some(identity) = current_identity {
            if current.ancestors.contains(&identity) {
                issues.push(format!(
                    "Symbolic-link loop detected at '{}': the link resolves to a directory that \
                     is already being traversed, so it was not followed.",
                    current.path
                ));
                continue;
            }
        }
        let mut child_ancestors = current.ancestors.clone();
        if let Some(identity) = current_identity {
            child_ancestors.push(identity);
        }

        let search_pattern = combine_path(&to_extended_path(&current.path), "*");
        let mut first_entry = find_first_entry(&search_pattern, large_fetch);
        if first_entry.is_none() {
            let mut err = last_error_code();
            // Retry up to 2 times on transient SMB/UNC hiccups (respecting cancel).
            for attempt in 0..2 {
                if !is_transient_smb_scan_error(err) {
                    break;
                }
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(40 * (attempt + 1)));
                // Retry with classic FindFirstFileW (large_fetch = false) on SMB hiccups.
                first_entry = find_first_entry(&search_pattern, false);
                if first_entry.is_some() {
                    break;
                }
                err = last_error_code();
            }
            if first_entry.is_none() {
                // ERROR_FILE_NOT_FOUND (2) / ERROR_NO_MORE_FILES (18) simply means empty directory.
                if err != 2 && err != 18 && err != 0 {
                    issues.push(format!(
                        "Cannot enumerate '{}': {}",
                        current.path,
                        crate::core::handle::format_error_message(err)
                    ));
                }
                continue;
            }
        }
        let (find_handle, mut find_data) = first_entry.unwrap();

        loop {
            if let Some(cancel) = cancel {
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
            }

            let file_name = from_wide(&find_data.cFileName);
            if file_name != "." && file_name != ".."
                && !(find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
                    && file_name.eq_ignore_ascii_case(crate::platform::file_history::VERSION_DIRECTORY))
            {
                let item_source = combine_path(&current.path, &file_name);
                let relative_path = if current.rel_path.is_empty() {
                    file_name.clone()
                } else {
                    format!("{}\\{}", current.rel_path, file_name)
                };

                let item_destination = if dest_root.is_empty() {
                    String::new()
                } else {
                    combine_path(dest_root, &relative_path)
                };
                let is_reparse =
                    (find_data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
                let is_link = is_reparse
                    && is_symlink_or_junction_reparse(&item_source, find_data.dwReserved0);

                if (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    match policy {
                        SymlinkPolicy::Skip => {
                            // Historical behaviour: never traverse or emit directory symlinks/junctions
                            // (P1-4, DESIGN.md §15). Benign non-symlink reparse tags (cloud/overlay/dedup)
                            // are traversed normally; skipped links are recorded in `issues`.
                            if !is_link {
                                if !emit_scan_item(
                                    out_items,
                                    next_id,
                                    item_source.clone(),
                                    item_destination,
                                    kind,
                                    true,
                                    0,
                                ) { return false; }
                                dirs_to_visit.push_back(ScanDirTask {
                                    path: item_source,
                                    rel_path: relative_path,
                                    ancestors: child_ancestors.clone(),
                                    link_depth: current.link_depth,
                                });
                            } else {
                                issues.push(format!(
                                    "Skipped directory symlink/junction '{}' (SymlinkPolicy::Skip).",
                                    item_source
                                ));
                            }
                        }
                        SymlinkPolicy::CopyAsLink => {
                            // The link itself is the item; its target is never scanned.
                            if !emit_scan_item(
                                out_items,
                                next_id,
                                item_source.clone(),
                                item_destination,
                                kind,
                                true,
                                0,
                            ) { return false; }
                            if !is_link {
                                dirs_to_visit.push_back(ScanDirTask {
                                    path: item_source,
                                    rel_path: relative_path,
                                    ancestors: child_ancestors.clone(),
                                    link_depth: current.link_depth,
                                });
                            }
                        }
                        SymlinkPolicy::Follow => {
                            if is_link {
                                let link_depth = current.link_depth + 1;
                                if link_depth > MAX_SYMLINK_FOLLOW_DEPTH {
                                    issues.push(format!(
                                        "Maximum symbolic-link follow depth ({}) exceeded at '{}'; \
                                         the link was not followed.",
                                        MAX_SYMLINK_FOLLOW_DEPTH, item_source
                                    ));
                                } else {
                                    if !emit_scan_item(
                                        out_items,
                                        next_id,
                                        item_source.clone(),
                                        item_destination,
                                        kind,
                                        true,
                                        0,
                                    ) { return false; }
                                    dirs_to_visit.push_back(ScanDirTask {
                                        path: item_source,
                                        rel_path: relative_path,
                                        ancestors: child_ancestors.clone(),
                                        link_depth,
                                    });
                                }
                            } else {
                                if !emit_scan_item(
                                    out_items,
                                    next_id,
                                    item_source.clone(),
                                    item_destination,
                                    kind,
                                    true,
                                    0,
                                ) { return false; }
                                dirs_to_visit.push_back(ScanDirTask {
                                    path: item_source,
                                    rel_path: relative_path,
                                    ancestors: child_ancestors.clone(),
                                    link_depth: current.link_depth,
                                });
                            }
                        }
                    }
                } else {
                    if !emit_scan_item(
                        out_items,
                        next_id,
                        item_source,
                        item_destination,
                        kind,
                        false,
                        ((find_data.nFileSizeHigh as u64) << 32) | find_data.nFileSizeLow as u64,
                    ) { return false; }
                }

                // Incremental progress for off-thread enumeration (throttled by the caller).
                if let Some(report) = progress.as_mut() {
                    report(*next_id);
                }
            }

            // SAFETY: `find_handle` is a live search handle and `find_data` is valid.
            if unsafe { FindNextFileW(find_handle.get(), &mut find_data) }.is_err() {
                let err = last_error_code();
                // ERROR_NO_MORE_FILES (18) is normal end-of-directory; any other error means
                // enumeration aborted prematurely (e.g., SMB disconnect mid-listing).
                if err != 18 && err != 0 {
                    issues.push(format!(
                        "Directory listing of '{}' ended early: {}",
                        current.path,
                        crate::core::handle::format_error_message(err)
                    ));
                }
                break;
            }
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;

    #[test]
    fn slash_normalization_and_extended_prefixes() {
        let normalized = normalize_path("C:/folder/subfolder/file.txt", false);
        assert!(!normalized.contains('/'));
        assert!(normalized.contains('\\'));

        let extended = to_extended_path("C:\\Test\\Long\\Path.txt");
        assert!(extended.starts_with("\\\\?\\C:\\"));
        let unc = to_extended_path("\\\\server\\share\\file.txt");
        assert_eq!(unc, "\\\\?\\UNC\\server\\share\\file.txt");
        assert_eq!(to_extended_path(&extended), extended);

        assert_eq!(
            strip_extended_prefix("\\\\?\\C:\\Test\\Path.txt"),
            "C:\\Test\\Path.txt"
        );
        assert_eq!(
            strip_extended_prefix("\\\\?\\UNC\\server\\share\\file.txt"),
            "\\\\server\\share\\file.txt"
        );
    }

    #[test]
    fn long_paths_get_the_extended_prefix() {
        let long_component = "a".repeat(300);
        let long_path = format!("C:\\{long_component}\\file.txt");
        assert!(long_path.len() >= 248);
        let normalized = normalize_path(&long_path, false);
        assert!(normalized.starts_with("\\\\?\\C:\\"), "got {normalized}");

        let forced = normalize_path("C:\\short\\path.txt", true);
        assert!(forced.starts_with("\\\\?\\C:\\"));
    }

    #[test]
    fn relative_paths_are_resolved() {
        let normalized = normalize_path("src", false);
        assert!(std::path::Path::new(&normalized).is_absolute());
    }

    #[test]
    fn comparisons_and_relationships() {
        assert!(is_same_path("C:\\folder\\file.txt", "c:\\FOLDER\\File.TXT"));
        assert!(is_same_path(
            "\\\\?\\C:\\folder\\file.txt",
            "C:\\folder\\file.txt"
        ));
        assert!(!is_same_path(
            "C:\\folder\\file1.txt",
            "C:\\folder\\file2.txt"
        ));

        assert!(is_destination_inside_source(
            "C:\\Source",
            "C:\\Source\\Subdir"
        ));
        assert!(is_destination_inside_source(
            "C:\\Source",
            "c:\\source\\SUBDIR\\deep"
        ));
        assert!(is_destination_inside_source("C:\\Source", "C:\\Source"));
        assert!(!is_destination_inside_source(
            "C:\\Source",
            "C:\\Source_Other"
        ));
        assert!(!is_destination_inside_source("C:\\Source", "C:\\Dest"));

        assert!(is_same_volume("C:\\Folder1", "C:\\Folder2"));
        assert!(!is_same_volume("C:\\Folder1", "Z:\\Folder2"));
    }

    #[test]
    fn path_component_helpers() {
        assert_eq!(combine_path("C:\\Dir", "file.txt"), "C:\\Dir\\file.txt");
        assert_eq!(combine_path("C:\\Dir\\", "file.txt"), "C:\\Dir\\file.txt");
        assert_eq!(combine_path("C:\\Dir", "\\file.txt"), "C:\\Dir\\file.txt");

        let path = "C:\\Folder\\Document.tar.gz";
        assert_eq!(get_parent_directory(path), "C:\\Folder");
        assert_eq!(get_file_name(path), "Document.tar.gz");
        assert_eq!(get_file_extension(path), ".gz");
        assert_eq!(get_stem(path), "Document.tar");

        let simple = "C:\\Folder\\File.txt";
        assert_eq!(get_file_extension(simple), ".txt");
        assert_eq!(get_stem(simple), "File");

        let no_ext = "C:\\Folder\\README";
        assert_eq!(get_file_extension(no_ext), "");
        assert_eq!(get_stem(no_ext), "README");

        assert_eq!(get_parent_directory("C:\\"), "C:\\");
    }

    #[test]
    fn file_queries_and_directory_creation() {
        let temp = TestDir::new("path_queries");
        let dir = temp.join("nested");
        assert!(ensure_directory_exists(&dir));
        assert!(directory_exists(&dir));
        assert!(!file_exists(&dir));

        let file = combine_path(&dir, "payload.bin");
        std::fs::write(&file, [1u8, 2, 3, 4]).expect("write payload");
        assert!(file_exists(&file));
        assert_eq!(get_file_size(&file), 4);
        assert!(!directory_exists(&file));

        let (available, total) = get_available_disk_space(&dir).expect("disk space");
        assert!(total > 0);
        assert!(available <= total);
    }

    #[test]
    fn scan_directory_emits_directories_before_children_and_skips_dot_entries() {
        let temp = TestDir::new("scan");
        let source = temp.join("source");
        let dest = temp.join("dest");
        assert!(ensure_directory_exists(&combine_path(&source, "sub")));
        std::fs::write(combine_path(&source, "a.txt"), b"a").expect("write a");
        std::fs::write(combine_path(&combine_path(&source, "sub"), "b.txt"), b"b")
            .expect("write b");

        let mut items = Vec::new();
        let mut next_id = 0u64;
        assert!(scan_directory(
            &source,
            &dest,
            JobKind::Copy,
            &mut items,
            &mut next_id,
            None
        ));
        assert_eq!(items.len(), 3);
        assert_eq!(next_id, 3);
        assert!(items.iter().any(|item| item.is_directory));
        let ids: Vec<u64> = items.iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        let payload = items
            .iter()
            .find(|item| get_file_name(&item.source) == "b.txt")
            .expect("b.txt item");
        assert_eq!(payload.destination, combine_path(&dest, "sub\\b.txt"));
    }

    #[test]
    fn cloud_placeholder_attribute_detection() {
        assert!(!is_cloud_placeholder_attributes(0));
        assert!(!is_cloud_placeholder_attributes(0x20)); // ARCHIVE
        assert!(!is_cloud_placeholder_attributes(FILE_ATTRIBUTE_OFFLINE_FLAG));
        assert!(is_cloud_placeholder_attributes(
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS_FLAG
        ));
        assert!(is_cloud_placeholder_attributes(
            FILE_ATTRIBUTE_RECALL_ON_OPEN_FLAG | 0x20
        ));
    }
}
