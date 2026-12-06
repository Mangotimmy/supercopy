//! File attribute, timestamp and security metadata — port of `src/core/MetadataHandler.cpp`.

use windows::Win32::Foundation::{LocalFree, FILETIME, GENERIC_READ, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileBasicInfo, GetFileAttributesW, GetFileInformationByHandle, GetFileTime,
    SetFileAttributesW, SetFileInformationByHandle, SetFileTime, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
    FILE_ATTRIBUTE_TEMPORARY, FILE_BASIC_INFO, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
};

use crate::core::handle::ScopedHandle;
use crate::core::path_utils::{probe_file_attributes_ex, to_extended_path, to_wide, wide_ptr};

/// `INVALID_FILE_ATTRIBUTES` (`GetFileAttributesW` failure sentinel).
pub const INVALID_FILE_ATTRIBUTES: u32 =
    windows::Win32::Storage::FileSystem::INVALID_FILE_ATTRIBUTES;

/// Creation/last-access/last-write timestamps, mirroring the three `FILETIME` out-params of
/// `MetadataHandler::GetTimestamps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTimestamps {
    /// Creation time.
    pub creation: FILETIME,
    /// Last access time.
    pub last_access: FILETIME,
    /// Last write time.
    pub last_write: FILETIME,
}

/// Reads `GetFileAttributesW` (`INVALID_FILE_ATTRIBUTES` on failure).
///
/// Port of `MetadataHandler::GetAttributes`.
pub fn get_attributes(path: &str) -> u32 {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated.
    unsafe { GetFileAttributesW(wide_ptr(&wide)) }
}

/// Applies attributes with `SetFileAttributesW`.
///
/// Port of `MetadataHandler::SetAttributes`.
pub fn set_attributes(path: &str, attributes: u32) -> bool {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated.
    unsafe { SetFileAttributesW(wide_ptr(&wide), FILE_FLAGS_AND_ATTRIBUTES(attributes)) }.is_ok()
}

/// Clears `FILE_ATTRIBUTE_READONLY` before an overwrite.
///
/// Port of `MetadataHandler::ClearReadOnly`.
pub fn clear_read_only(path: &str) -> bool {
    let attributes = get_attributes(path);
    if attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_READONLY.0) != 0 {
        return set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY.0);
    }
    true
}

/// Masks out system-managed attributes that should not be set directly, returning
/// `FILE_ATTRIBUTE_NORMAL` when no user-settable attribute bit is present.
pub fn normalize_settable_attributes(source_attributes: u32) -> u32 {
    let mut settable = source_attributes
        & (FILE_ATTRIBUTE_READONLY.0
            | FILE_ATTRIBUTE_HIDDEN.0
            | FILE_ATTRIBUTE_SYSTEM.0
            | FILE_ATTRIBUTE_ARCHIVE.0
            | FILE_ATTRIBUTE_TEMPORARY.0
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0);
    if settable == 0 {
        settable = FILE_ATTRIBUTE_NORMAL.0;
    }
    settable
}

/// Copies the source attributes to the destination (best effort).
///
/// Port of `MetadataHandler::CopyAttributes`.
pub fn copy_attributes(source_path: &str, destination_path: &str) -> bool {
    let source_attributes = get_attributes(source_path);
    if source_attributes == INVALID_FILE_ATTRIBUTES {
        return false;
    }

    set_attributes(
        destination_path,
        normalize_settable_attributes(source_attributes),
    )
}

fn filetime_to_i64(ft: FILETIME) -> i64 {
    (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
}

/// Copies timestamps and/or attributes directly from an open source handle to an open destination
/// handle before closing them, avoiding redundant `CreateFileW`/`CloseHandle` and
/// `SetFileAttributesW` round-trips per file.
///
/// Combines timestamps and attributes into a single `SetFileInformationByHandle(FileBasicInfo)`
/// syscall on NTFS/modern volumes, falling back to separate `SetFileTime` and `FileBasicInfo`
/// calls if a filesystem rejects the combined update.
///
/// Returns `(timestamps_applied, attributes_applied)`.
pub fn copy_metadata_by_handles(
    source_handle: HANDLE,
    destination_handle: HANDLE,
    preserve_timestamps: bool,
    preserve_attributes: bool,
) -> (bool, bool) {
    if !preserve_timestamps && !preserve_attributes {
        return (true, true);
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `source_handle` is a valid open handle and `info` is a valid out-parameter.
    if unsafe { GetFileInformationByHandle(source_handle, &mut info) }.is_err() {
        return (false, false);
    }

    let settable = if preserve_attributes {
        normalize_settable_attributes(info.dwFileAttributes)
    } else {
        0
    };
    let combined = FILE_BASIC_INFO {
        CreationTime: if preserve_timestamps {
            filetime_to_i64(info.ftCreationTime)
        } else {
            0
        },
        LastAccessTime: if preserve_timestamps {
            filetime_to_i64(info.ftLastAccessTime)
        } else {
            0
        },
        LastWriteTime: if preserve_timestamps {
            filetime_to_i64(info.ftLastWriteTime)
        } else {
            0
        },
        ChangeTime: 0,
        FileAttributes: settable,
    };
    // SAFETY: `destination_handle` is open with `GENERIC_WRITE` (includes `FILE_WRITE_ATTRIBUTES`)
    // and `combined` matches `FileBasicInfo`.
    if unsafe {
        SetFileInformationByHandle(
            destination_handle,
            FileBasicInfo,
            &combined as *const FILE_BASIC_INFO as *const core::ffi::c_void,
            core::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .is_ok()
    {
        return (true, true);
    }

    let timestamps_ok = if preserve_timestamps {
        // SAFETY: `destination_handle` is open with `GENERIC_WRITE` (which includes
        // `FILE_WRITE_ATTRIBUTES`).
        unsafe {
            SetFileTime(
                destination_handle,
                Some(&info.ftCreationTime),
                Some(&info.ftLastAccessTime),
                Some(&info.ftLastWriteTime),
            )
        }
        .is_ok()
    } else {
        true
    };

    let attributes_ok = if preserve_attributes {
        let basic_info = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: settable,
        };
        // SAFETY: `destination_handle` is valid and `basic_info` matches `FileBasicInfo`.
        unsafe {
            SetFileInformationByHandle(
                destination_handle,
                FileBasicInfo,
                &basic_info as *const FILE_BASIC_INFO as *const core::ffi::c_void,
                core::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .is_ok()
    } else {
        true
    };

    (timestamps_ok, attributes_ok)
}

/// Reads all three timestamps of a file/directory.
///
/// Port of `MetadataHandler::GetTimestamps`.
pub fn get_timestamps(path: &str) -> Option<FileTimestamps> {
    // Fast path: `GetFileAttributesExW` returns all three timestamps without opening/closing a
    // file handle (saves an `SMB2_CREATE` + `SMB2_CLOSE` pair on network shares).
    if let Some(data) = probe_file_attributes_ex(path) {
        return Some(FileTimestamps {
            creation: data.ftCreationTime,
            last_access: data.ftLastAccessTime,
            last_write: data.ftLastWriteTime,
        });
    }

    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated; the handle is owned by the wrapper.
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            HANDLE(std::ptr::null_mut()),
        )
    }
    .ok()
    .map(ScopedHandle::new)?;

    let mut creation = FILETIME::default();
    let mut last_access = FILETIME::default();
    let mut last_write = FILETIME::default();
    // SAFETY: the handle is valid and all out-pointers are valid.
    let ok = unsafe {
        GetFileTime(
            handle.get(),
            Some(&mut creation),
            Some(&mut last_access),
            Some(&mut last_write),
        )
    }
    .is_ok();
    ok.then_some(FileTimestamps {
        creation,
        last_access,
        last_write,
    })
}

/// Converts a Windows `FILETIME` to standard Unix timestamp seconds.
pub fn filetime_to_unix(ft: &FILETIME) -> u64 {
    let ft_u64 = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ft_u64 >= 116444736000000000 {
        (ft_u64 - 116444736000000000) / 10_000_000
    } else {
        0
    }
}

/// Queries the last-write time of a file as Unix timestamp seconds.
pub fn get_file_last_write_unix(path: &str) -> Option<u64> {
    get_timestamps(path).map(|ts| filetime_to_unix(&ts.last_write))
}

/// Applies creation/last-access/last-write timestamps.
///
/// Port of `MetadataHandler::SetTimestamps`.
pub fn set_timestamps(path: &str, timestamps: &FileTimestamps) -> bool {
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: `wide` is NUL-terminated; the handle is owned by the wrapper.
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            windows::Win32::Foundation::HANDLE(std::ptr::null_mut()),
        )
    }
    .ok()
    .map(ScopedHandle::new);

    let Some(handle) = handle else {
        return false;
    };

    let creation = timestamps.creation;
    let last_access = timestamps.last_access;
    let last_write = timestamps.last_write;
    // SAFETY: the handle is valid and the FILETIME pointers are valid for the call.
    unsafe {
        SetFileTime(
            handle.get(),
            Some(&creation),
            Some(&last_access),
            Some(&last_write),
        )
    }
    .is_ok()
}

/// Copies timestamps from source to destination (best effort).
///
/// Port of `MetadataHandler::CopyTimestamps`.
pub fn copy_timestamps(source_path: &str, destination_path: &str) -> bool {
    match get_timestamps(source_path) {
        Some(timestamps) => set_timestamps(destination_path, &timestamps),
        None => false,
    }
}

/// Sets creation, access, and modification timestamps to 1980-01-01 00:00:00 UTC (FastCopy parity).
pub fn set_timestamp_1980(path: &str) -> bool {
    let ft_u64: u64 = 119_600_064_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: (ft_u64 & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ft_u64 >> 32) as u32,
    };
    let ts = FileTimestamps {
        creation: ft,
        last_access: ft,
        last_write: ft,
    };
    set_timestamps(path, &ts)
}

/// Clears the 1980 verification marker by stamping the current system time.
///
/// `timestamp_1980_until_verified` writes the 1980 marker *before* verification; when the file is
/// not time-preserved there is nothing to restore from the source afterwards, so a successful
/// copy must remove the marker explicitly — otherwise a verified destination keeps looking
/// "unverified" to a later `resume_1980` run.
pub fn set_timestamp_now(path: &str) -> bool {
    // FILETIME epoch is 1601-01-01; Unix seconds → 100 ns ticks, no Win32 call needed.
    const UNIX_EPOCH_AS_FILETIME_SECS: u64 = 11_644_473_600;
    let unix_seconds = match std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
    {
        Ok(elapsed) => elapsed.as_secs(),
        Err(_) => return false,
    };
    let ticks = (unix_seconds + UNIX_EPOCH_AS_FILETIME_SECS).saturating_mul(10_000_000);
    let now = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let ts = FileTimestamps {
        creation: now,
        last_access: now,
        last_write: now,
    };
    set_timestamps(path, &ts)
}

/// Copies the ACL and/or owner from source to destination. Best effort: a missing privilege is
/// logged by the caller and never aborts the copy (DESIGN.md section 8).
///
/// Port of `MetadataHandler::CopySecurityInfo`.
pub fn copy_security_info(
    source_path: &str,
    destination_path: &str,
    copy_acl: bool,
    copy_owner: bool,
) -> bool {
    let mut security_info = OBJECT_SECURITY_INFORMATION(0);
    if copy_acl {
        security_info |= DACL_SECURITY_INFORMATION;
    }
    if copy_owner {
        security_info |= OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
    }
    if security_info.0 == 0 {
        return true;
    }

    let source_extended = to_extended_path(source_path);
    let destination_extended = to_extended_path(destination_path);
    let source_wide = to_wide(&source_extended);
    let destination_wide = to_wide(&destination_extended);

    let mut owner = PSID(std::ptr::null_mut());
    let mut group = PSID(std::ptr::null_mut());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());

    // SAFETY: all out-pointers are valid for the duration of the call.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide_ptr(&source_wide),
            SE_FILE_OBJECT,
            security_info,
            if copy_owner { Some(&mut owner) } else { None },
            if copy_owner { Some(&mut group) } else { None },
            if copy_acl { Some(&mut dacl) } else { None },
            None,
            &mut descriptor,
        )
    };

    if status.0 != 0 || descriptor.0.is_null() {
        return false;
    }

    // SAFETY: the source descriptor was successfully retrieved above and the destination path is
    // NUL-terminated. The owner/group SIDs and ACL are borrowed from the descriptor.
    let set_status = unsafe {
        SetNamedSecurityInfoW(
            wide_ptr(&destination_wide),
            SE_FILE_OBJECT,
            security_info,
            if copy_owner {
                PSID(owner.0)
            } else {
                PSID(std::ptr::null_mut())
            },
            if copy_owner {
                PSID(group.0)
            } else {
                PSID(std::ptr::null_mut())
            },
            if copy_acl {
                Some(dacl as *const ACL)
            } else {
                None
            },
            None,
        )
    };

    // SAFETY: the descriptor was allocated by GetNamedSecurityInfoW and must be freed with
    // LocalFree.
    unsafe {
        let _ = LocalFree(HLOCAL(descriptor.0));
    }

    set_status.0 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN};

    #[test]
    fn attributes_round_trip_and_copy() {
        let temp = TestDir::new("metadata_attrs");
        let source = temp.join("source.txt");
        let destination = temp.join("destination.txt");
        std::fs::write(&source, b"source").expect("write source");
        std::fs::write(&destination, b"destination").expect("write destination");

        let target = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0;
        assert!(set_attributes(&source, target));
        let retrieved = get_attributes(&source);
        assert_ne!(retrieved & FILE_ATTRIBUTE_READONLY.0, 0);
        assert_ne!(retrieved & FILE_ATTRIBUTE_HIDDEN.0, 0);

        assert!(clear_read_only(&source));
        let cleared = get_attributes(&source);
        assert_eq!(cleared & FILE_ATTRIBUTE_READONLY.0, 0);
        assert_ne!(cleared & FILE_ATTRIBUTE_HIDDEN.0, 0);

        assert!(copy_attributes(&source, &destination));
        assert_ne!(
            get_attributes(&destination) & FILE_ATTRIBUTE_HIDDEN.0,
            0,
            "hidden attribute should be copied"
        );

        assert!(set_attributes(&source, FILE_ATTRIBUTE_NORMAL.0));
        assert!(set_attributes(&destination, FILE_ATTRIBUTE_NORMAL.0));
        assert_eq!(get_attributes(&destination) & FILE_ATTRIBUTE_DIRECTORY.0, 0);
    }

    #[test]
    fn timestamps_round_trip_and_copy() {
        let temp = TestDir::new("metadata_times");
        let source = temp.join("source_time.txt");
        let destination = temp.join("destination_time.txt");
        std::fs::write(&source, b"source").expect("write source");
        std::fs::write(&destination, b"destination").expect("write destination");

        let timestamps = FileTimestamps {
            creation: FILETIME {
                dwLowDateTime: 1_000_000,
                dwHighDateTime: 2_000_000,
            },
            last_access: FILETIME {
                dwLowDateTime: 3_000_000,
                dwHighDateTime: 4_000_000,
            },
            last_write: FILETIME {
                dwLowDateTime: 5_000_000,
                dwHighDateTime: 6_000_000,
            },
        };
        assert!(set_timestamps(&source, &timestamps));
        let read = get_timestamps(&source).expect("timestamps");
        assert_eq!(
            read.creation.dwLowDateTime,
            timestamps.creation.dwLowDateTime
        );
        assert_eq!(
            read.creation.dwHighDateTime,
            timestamps.creation.dwHighDateTime
        );
        assert_eq!(
            read.last_write.dwLowDateTime,
            timestamps.last_write.dwLowDateTime
        );
        assert_eq!(
            read.last_write.dwHighDateTime,
            timestamps.last_write.dwHighDateTime
        );

        assert!(copy_timestamps(&source, &destination));
        let destination_read = get_timestamps(&destination).expect("destination timestamps");
        assert_eq!(
            destination_read.creation.dwLowDateTime,
            timestamps.creation.dwLowDateTime
        );
        assert_eq!(
            destination_read.last_write.dwHighDateTime,
            timestamps.last_write.dwHighDateTime
        );
    }

    #[test]
    fn security_info_is_a_no_op_when_nothing_is_requested() {
        let temp = TestDir::new("metadata_security");
        let source = temp.join("source.txt");
        std::fs::write(&source, b"source").expect("write source");
        assert!(copy_security_info(&source, &source, false, false));
    }
}
