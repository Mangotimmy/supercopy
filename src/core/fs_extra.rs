//! Extra NTFS / volume helpers used by the engine: alternate streams, hard links, 1980 stamps,
//! volume classification and the verification record stream.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_WRITE_FAULT, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CreateHardLinkW, FindFirstStreamW, FindNextStreamW,
    FindStreamInfoStandard, GetDriveTypeW, GetFileInformationByHandle, GetVolumeInformationW,
    ReadFile, WriteFile, BY_HANDLE_FILE_INFORMATION, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    WIN32_FIND_STREAM_DATA,
};

use crate::core::handle::{last_error_code, ScopedFindHandle, ScopedHandle};
use crate::core::metadata::get_timestamps;
use crate::core::path_utils::{to_extended_path, to_wide, wide_ptr};

/// 1980-01-01 00:00:00 UTC as a FILETIME tick count.
const FILETIME_1980: u64 = 119_600_064_000_000_000;

fn filetime_ticks(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// True when the last-write time of `path` is exactly the 1980 verification marker.
pub fn is_dated_1980(path: &str) -> bool {
    get_timestamps(path)
        .map(|ts| filetime_ticks(&ts.last_write) == FILETIME_1980)
        .unwrap_or(false)
}

/// Opens `path` with the given access; used for plain and `path:stream` targets.
fn open_file(path_extended: &str, access: u32, create: bool) -> Option<ScopedHandle> {
    let wide = to_wide(path_extended);
    // SAFETY: the path is NUL-terminated and outlives the call.
    unsafe {
        CreateFileW(
            wide_ptr(&wide),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            if create { CREATE_ALWAYS } else { OPEN_EXISTING },
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            HANDLE(std::ptr::null_mut()),
        )
    }
    .ok()
    .map(ScopedHandle::new)
}

fn copy_handle_contents(src: &ScopedHandle, dst: &ScopedHandle) -> Result<(), u32> {
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: both handles are valid and the buffer is a valid mutable slice.
        unsafe { ReadFile(src.get(), Some(&mut buffer), Some(&mut read), None) }
            .map_err(|_| last_error_code().max(1))?;
        if read == 0 {
            return Ok(());
        }
        let mut offset = 0usize;
        let total = read as usize;
        while offset < total {
            let mut written = 0u32;
            // SAFETY: as above.
            unsafe {
                WriteFile(
                    dst.get(),
                    Some(&buffer[offset..total]),
                    Some(&mut written),
                    None,
                )
            }
            .map_err(|_| last_error_code().max(1))?;
            if written == 0 {
                let err = last_error_code();
                return Err(if err != 0 { err } else { ERROR_WRITE_FAULT.0 });
            }
            offset += written as usize;
        }
    }
}

/// Copies every named NTFS data stream (everything except the main `::$DATA`).
/// Returns the number of streams copied, or the Win32 error of the first failure.
pub fn copy_alternate_streams(source: &str, destination: &str) -> Result<u32, u32> {
    let source_extended = to_extended_path(source);
    let destination_extended = to_extended_path(destination);
    let source_wide = to_wide(&source_extended);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: the path is NUL-terminated and `data` is a valid out-buffer for the standard level.
    let find = unsafe {
        FindFirstStreamW(
            PCWSTR(source_wide.as_ptr()),
            FindStreamInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
            0,
        )
    };
    let Ok(find_raw) = find else {
        // Volumes without stream support (FAT) simply have nothing to copy.
        return Ok(0);
    };
    let find = ScopedFindHandle::new(find_raw);
    let mut copied = 0u32;
    let mut first_error = 0u32;
    loop {
        let end = data.cStreamName.iter().position(|c| *c == 0).unwrap_or(data.cStreamName.len());
        let name = String::from_utf16_lossy(&data.cStreamName[..end]);
        if !name.is_empty() && name != "::$DATA" {
            let src_stream = format!("{source_extended}{name}");
            let dst_stream = format!("{destination_extended}{name}");
            // Open source first so a missing/inaccessible source stream never truncates or
            // creates an empty destination stream and never clobbers `GetLastError()`.
            let result = match open_file(&src_stream, GENERIC_READ.0, false) {
                Some(src) => match open_file(&dst_stream, GENERIC_WRITE.0, true) {
                    Some(dst) => copy_handle_contents(&src, &dst),
                    None => Err(last_error_code().max(1)),
                },
                None => Err(last_error_code().max(1)),
            };
            match result {
                Ok(()) => copied += 1,
                Err(error) => {
                    if first_error == 0 {
                        first_error = error;
                    }
                }
            }
        }
        // SAFETY: `find` is a live stream search handle.
        if unsafe { FindNextStreamW(find.get(), &mut data as *mut _ as *mut core::ffi::c_void) }.is_err() {
            break;
        }
    }
    drop(find);
    if first_error != 0 {
        Err(first_error)
    } else {
        Ok(copied)
    }
}

/// Writes the verification record into the `:sc_verify` alternate stream of `destination`.
pub fn write_verify_info(destination: &str, text: &str) -> bool {
    let stream = format!("{}:sc_verify", to_extended_path(destination));
    let Some(handle) = open_file(&stream, GENERIC_WRITE.0, true) else {
        return false;
    };
    let mut written = 0u32;
    // SAFETY: the handle is valid; the slice is initialized.
    unsafe { WriteFile(handle.get(), Some(text.as_bytes()), Some(&mut written), None) }.is_ok()
}

/// Volume serial, file index and link count of a file (hard-link identity).
pub fn file_identity(path: &str) -> Option<(u32, u64, u32)> {
    let handle = open_file(&to_extended_path(path), 0, false)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is valid and `info` is a valid out-parameter.
    unsafe { GetFileInformationByHandle(handle.get(), &mut info) }.ok()?;
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    Some((info.dwVolumeSerialNumber, index, info.nNumberOfLinks))
}

/// Creates `new_link` as a hard link to `existing`.
pub fn create_hard_link(new_link: &str, existing: &str) -> bool {
    let new_wide = to_wide(&to_extended_path(new_link));
    let existing_wide = to_wide(&to_extended_path(existing));
    // SAFETY: both paths are NUL-terminated.
    unsafe { CreateHardLinkW(PCWSTR(new_wide.as_ptr()), PCWSTR(existing_wide.as_ptr()), None) }.is_ok()
}

/// `X:\` or `\\server\share\` for a path (empty when unknown).
pub fn volume_root(path: &str) -> String {
    let trimmed = crate::core::path_utils::strip_extended_prefix(path.trim());
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && (bytes[0] as char).is_ascii_alphabetic() {
        return format!("{}:\\", (bytes[0] as char).to_ascii_uppercase());
    }
    if let Some(rest) = trimmed.strip_prefix("\\\\") {
        let mut parts = rest.split(['\\', '/']);
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
            if !server.is_empty() && !share.is_empty() {
                return format!("\\\\{server}\\{share}\\");
            }
        }
    }
    String::new()
}

/// File system name of the volume that holds `path` (e.g. `NTFS`, `FAT32`), empty on failure.
pub fn volume_file_system(path: &str) -> String {
    let root = volume_root(path);
    if root.is_empty() {
        return String::new();
    }
    let root_wide = to_wide(&root);
    let mut name = [0u16; 64];
    // SAFETY: the root is NUL-terminated and `name` is a valid buffer.
    let ok = unsafe {
        GetVolumeInformationW(PCWSTR(root_wide.as_ptr()), None, None, None, None, Some(&mut name))
    }
    .is_ok();
    if !ok {
        return String::new();
    }
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}

/// True for FAT / FAT32 / exFAT volumes (coarse timestamps, DST sensitivity).
pub fn is_fat_volume(path: &str) -> bool {
    let fs = volume_file_system(path).to_ascii_uppercase();
    fs.starts_with("FAT") || fs == "EXFAT"
}

/// True when the path lives on a removable drive (SD card, USB stick).
pub fn is_removable_drive(path: &str) -> bool {
    let root = volume_root(path);
    if root.is_empty() || root.starts_with("\\\\") {
        return false;
    }
    let root_wide = to_wide(&root);
    // SAFETY: the root is NUL-terminated.
    unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) == 2 }
}

/// True when the path is a UNC network share (`\\server\share\...`) or a mapped network drive
/// (`DRIVE_REMOTE` == 4).
pub fn is_network_drive_or_unc(path: &str) -> bool {
    let clean = crate::core::path_utils::strip_extended_prefix(path.trim());
    if clean.starts_with("\\\\") {
        return true;
    }
    let root = volume_root(&clean);
    if root.is_empty() {
        return false;
    }
    let root_wide = to_wide(&root);
    // SAFETY: the root is NUL-terminated.
    unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) == 4 }
}

/// xorshift64* generator for wipe patterns (no external RNG dependency).
pub struct WipeRng(u64);

impl WipeRng {
    pub fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self(nanos | 1)
    }

    pub fn fill(&mut self, buffer: &mut [u8]) {
        for chunk in buffer.chunks_mut(8) {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let value = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
            chunk.copy_from_slice(&value[..chunk.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_root_handles_drive_and_unc_paths() {
        assert_eq!(volume_root(r"c:\temp\file.txt"), r"C:\");
        assert_eq!(volume_root(r"\\srv\share\dir\f"), r"\\srv\share\");
        assert_eq!(volume_root("relative"), "");
    }

    #[test]
    fn wipe_rng_fills_every_byte_pattern_source() {
        let mut rng = WipeRng::new();
        let mut a = [0u8; 37];
        rng.fill(&mut a);
        assert!(a.iter().any(|b| *b != 0));
    }

    #[test]
    fn alternate_streams_round_trip_on_ntfs() {
        // Fixture under the repo's self-cleaning `TestDir` (`target/test-tmp`), never the OS temp
        // directory: on locked-down hosts spawned binaries are denied writes under `%TEMP%`, which
        // used to surface as a confusing `NotFound` panic on the first fixture write.
        let dir = crate::core::handle::test_support::TestDir::new("ads");
        let src_str = dir.join("a.txt");
        let dst_str = dir.join("b.txt");
        std::fs::write(&src_str, b"main").unwrap();
        std::fs::write(&dst_str, b"main").unwrap();
        if std::fs::write(format!("{src_str}:note"), b"hello").is_ok() {
            assert_eq!(copy_alternate_streams(&src_str, &dst_str), Ok(1));
            assert_eq!(std::fs::read(format!("{dst_str}:note")).unwrap(), b"hello");
        } else {
            // A FAT/exFAT volume legitimately has no alternate streams; anything else must support
            // them, so the assertions are never skipped silently.
            assert!(
                is_fat_volume(&src_str),
                "the :note stream could not be written on a non-FAT volume, so alternate streams \
                 are not working: {src_str}"
            );
        }
        assert!(write_verify_info(&dst_str, "algo=sha256"));
    }
}
