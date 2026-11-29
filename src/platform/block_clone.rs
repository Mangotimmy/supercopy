//! ReFS & Dev Drive Copy-on-Write Block Cloning (`FSCTL_DUPLICATE_EXTENTS_TO_FILE`).
//!
//! Provides instantaneous near-zero-latency file cloning for multi-gigabyte files
//! on Windows 11 ReFS and Dev Drive volumes without physical data duplication.

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    DeleteFileW, GetDiskFreeSpaceW, GetVolumeInformationW,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::core::path_utils::{to_extended_path, to_wide};

/// Flag indicating the filesystem supports block-level extent reference counting (Block Cloning).
const FILE_SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x08000000;

/// FSCTL_DUPLICATE_EXTENTS_TO_FILE control code.
const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x00098344;

/// Maximum ByteCount per `FSCTL_DUPLICATE_EXTENTS_TO_FILE` call (must be < 4 GiB and cluster-aligned).
const MAX_CLONE_CHUNK_BYTES: i64 = 2 * 1024 * 1024 * 1024; // 2 GiB (multiple of both 4 KiB and 64 KiB)

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct DuplicateExtentsData {
    file_handle: HANDLE,
    source_file_offset: i64,
    target_file_offset: i64,
    byte_count: i64,
}

/// Queries the volume's cluster size in bytes (`sectors_per_cluster * bytes_per_sector`),
/// falling back to 64 KiB (ReFS default) if unavailable.
fn query_volume_cluster_size(path: &str) -> i64 {
    let root = crate::core::fs_extra::volume_root(path);
    if root.is_empty() {
        return 64 * 1024;
    }
    let root_wide = to_wide(&root);
    let mut sectors_per_cluster = 0u32;
    let mut bytes_per_sector = 0u32;
    let mut free_clusters = 0u32;
    let mut total_clusters = 0u32;
    let ok = unsafe {
        GetDiskFreeSpaceW(
            PCWSTR::from_raw(root_wide.as_ptr()),
            Some(&mut sectors_per_cluster),
            Some(&mut bytes_per_sector),
            Some(&mut free_clusters),
            Some(&mut total_clusters),
        )
    }
    .is_ok();
    if ok {
        let cluster = (sectors_per_cluster as i64).saturating_mul(bytes_per_sector as i64);
        if cluster >= 4096 && (cluster & (cluster - 1)) == 0 {
            return cluster;
        }
    }
    64 * 1024
}

fn align_up_i64(size: u64, cluster_size: i64) -> Option<i64> {
    let size_i64 = i64::try_from(size).ok()?;
    let rem = size_i64 % cluster_size;
    if rem == 0 {
        Some(size_i64)
    } else {
        size_i64.checked_add(cluster_size - rem)
    }
}

/// Checks whether the volume hosting `path` supports CoW Block Cloning (e.g. ReFS or Dev Drive).
pub fn volume_supports_block_cloning(path: &str) -> bool {
    let drive_prefix = match crate::platform::topology::extract_drive_letter(path) {
        Some(letter) => format!("{}:\\", letter),
        None => return false,
    };
    let drive_wide = to_wide(&drive_prefix);

    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR::from_raw(drive_wide.as_ptr()),
            None,
            None,
            None,
            Some(&mut flags),
            None,
        )
    };

    ok.is_ok() && (flags & FILE_SUPPORTS_BLOCK_REFCOUNTING) != 0
}

/// Attempts to instantly duplicate all file extents from `source_handle` to `dest_handle`
/// on a supporting ReFS/Dev Drive filesystem, chunking into <= 2 GiB cluster-aligned calls.
pub fn try_block_clone_file_with_cluster(
    source_handle: HANDLE,
    dest_handle: HANDLE,
    file_size_bytes: u64,
    cluster_size: i64,
) -> bool {
    if file_size_bytes == 0 {
        return true;
    }
    let Some(aligned_total) = align_up_i64(file_size_bytes, cluster_size) else {
        return false;
    };
    let chunk_limit = (MAX_CLONE_CHUNK_BYTES / cluster_size).max(1) * cluster_size;
    let mut offset = 0i64;
    while offset < aligned_total {
        let byte_count = (aligned_total - offset).min(chunk_limit);
        let data = DuplicateExtentsData {
            file_handle: source_handle,
            source_file_offset: offset,
            target_file_offset: offset,
            byte_count,
        };
        let mut bytes_returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                dest_handle,
                FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                Some(&data as *const _ as *const std::ffi::c_void),
                std::mem::size_of::<DuplicateExtentsData>() as u32,
                None,
                0,
                Some(&mut bytes_returned),
                None,
            )
        };
        if ok.is_err() {
            return false;
        }
        offset += byte_count;
    }
    true
}

/// Attempts to instantly duplicate all file extents from `source_handle` to `dest_handle`
/// on a supporting ReFS/Dev Drive filesystem (default 64 KiB alignment).
pub fn try_block_clone_file(
    source_handle: HANDLE,
    dest_handle: HANDLE,
    file_size_bytes: u64,
) -> bool {
    try_block_clone_file_with_cluster(source_handle, dest_handle, file_size_bytes, 64 * 1024)
}

/// High-level block clone helper that opens both source and destination with the
/// required flags and attributes, sets the file allocation, and triggers
/// `FSCTL_DUPLICATE_EXTENTS_TO_FILE`. On failure, removes any partially-created destination file.
pub fn try_block_clone_paths(source_path: &str, destination_path: &str, file_size: u64) -> bool {
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, SetEndOfFile, SetFilePointerEx, CREATE_ALWAYS, FILE_BEGIN,
        FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use crate::core::handle::ScopedHandle;

    if file_size == 0 {
        return false;
    }
    let Ok(exact_size_i64) = i64::try_from(file_size) else {
        return false;
    };

    let cluster_size = query_volume_cluster_size(destination_path);
    let Some(aligned_byte_count) = align_up_i64(file_size, cluster_size) else {
        return false;
    };

    let src_ext = to_extended_path(source_path);
    let dst_ext = to_extended_path(destination_path);
    let src_wide = to_wide(&src_ext);
    let dst_wide = to_wide(&dst_ext);

    let src_res = unsafe {
        CreateFileW(
            PCWSTR::from_raw(src_wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE(std::ptr::null_mut()),
        )
    };
    let src_handle = match src_res {
        Ok(h) => ScopedHandle::new(h),
        Err(_) => return false,
    };

    let dst_res = unsafe {
        CreateFileW(
            PCWSTR::from_raw(dst_wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE(std::ptr::null_mut()),
        )
    };
    let mut dst_handle = match dst_res {
        Ok(h) => ScopedHandle::new(h),
        Err(_) => return false,
    };

    let prealloc_ok = unsafe {
        SetFilePointerEx(dst_handle.get(), aligned_byte_count, None, FILE_BEGIN).is_ok()
            && SetEndOfFile(dst_handle.get()).is_ok()
    };
    if !prealloc_ok {
        dst_handle.reset(INVALID_HANDLE_VALUE);
        let _ = unsafe { DeleteFileW(PCWSTR::from_raw(dst_wide.as_ptr())) };
        return false;
    }

    let cloned =
        try_block_clone_file_with_cluster(src_handle.get(), dst_handle.get(), file_size, cluster_size);
    if cloned {
        let truncated = unsafe {
            SetFilePointerEx(dst_handle.get(), exact_size_i64, None, FILE_BEGIN).is_ok()
                && SetEndOfFile(dst_handle.get()).is_ok()
        };
        if truncated {
            return true;
        }
    }

    dst_handle.reset(INVALID_HANDLE_VALUE);
    let _ = unsafe { DeleteFileW(PCWSTR::from_raw(dst_wide.as_ptr())) };
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_volume_supports_block_cloning_does_not_panic() {
        let _ = volume_supports_block_cloning(r"C:\");
    }
}
