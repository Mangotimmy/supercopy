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

/// SMB2/3 server-side copy IOCTL: request an opaque 24-byte resume key for the source file.
const FSCTL_SRV_REQUEST_RESUME_KEY: u32 = 0x00140078;

/// SMB2/3 server-side copy IOCTL: copy chunks directly on the remote SMB/NAS server without
/// streaming file bytes over the client's network interface.
const FSCTL_SRV_COPYCHUNK_WRITE: u32 = 0x001480F2;

/// Per-chunk size for SMB server-side copy (1 MiB, matching Windows CopyFileEx/Robocopy default).
const SMB_COPYCHUNK_SIZE: usize = 1024 * 1024;
/// Number of chunks per `FSCTL_SRV_COPYCHUNK_WRITE` batch (16 x 1 MiB = 16 MiB per round-trip).
const SMB_COPYCHUNK_BATCH: usize = 16;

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
    if !(512..=2 * 1024 * 1024).contains(&cluster_size)
        || !(cluster_size as u64).is_power_of_two()
        || file_size_bytes % cluster_size as u64 != 0 {
        return false;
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
        CreateFileW, SetEndOfFile, SetFilePointerEx, CREATE_NEW, FILE_BEGIN,
        FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use crate::core::handle::ScopedHandle;

    if file_size == 0 {
        return false;
    }
    let Ok(exact_size_i64) = i64::try_from(file_size) else {
        return false;
    };

    if !crate::core::path_utils::is_same_volume(source_path, destination_path) { return false; }
    let cluster_size = query_volume_cluster_size(destination_path);
    let aligned = exact_size_i64 - exact_size_i64 % cluster_size;
    if aligned == 0 { return false; }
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
            CREATE_NEW,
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
        try_block_clone_file_with_cluster(src_handle.get(), dst_handle.get(), aligned as u64, cluster_size);
    // FSCTL must not read past the source EOF. Copy the last partial cluster normally.
    let mut tail = vec![0u8; (exact_size_i64 - aligned) as usize];
    let mut got = 0;
    let mut wrote = 0;
    let copied = cloned && (tail.is_empty() || unsafe {
        use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        SetFilePointerEx(src_handle.get(), aligned, None, FILE_BEGIN).is_ok()
            && SetFilePointerEx(dst_handle.get(), aligned, None, FILE_BEGIN).is_ok()
            && ReadFile(src_handle.get(), Some(&mut tail), Some(&mut got), None).is_ok()
            && got as usize == tail.len()
            && WriteFile(dst_handle.get(), Some(&tail), Some(&mut wrote), None).is_ok()
            && wrote == got
    });
    if copied {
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

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct SrvRequestResumeKeyResponse {
    resume_key: [u8; 24],
    context_length: u32,
    context: [u8; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct SrvCopyChunk {
    source_offset: i64,
    target_offset: i64,
    length: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SrvCopyChunkCopy {
    source_key: [u8; 24],
    chunk_count: u32,
    reserved: u32,
    chunks: [SrvCopyChunk; SMB_COPYCHUNK_BATCH],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct SrvCopyChunkResponse {
    chunks_written: u32,
    chunk_bytes_written: u32,
    total_bytes_written: u32,
}

/// Extracts the SMB/UNC server hostname from `\\server\share\...` or `\\?\UNC\server\share\...`.
pub fn extract_unc_server(path: &str) -> Option<&str> {
    let rest = if let Some(r) = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\?\unc\"))
    {
        r
    } else if let Some(r) = path.strip_prefix(r"\\") {
        // Reject extended local paths like `\\?\C:\...` or device paths `\\.\...`
        if r.starts_with("?\\") || r.starts_with(".\\") {
            return None;
        }
        r
    } else {
        return None;
    };
    let server = rest.split(['\\', '/']).next().unwrap_or("");
    if server.is_empty() {
        None
    } else {
        Some(server)
    }
}

/// Returns `true` when both paths are UNC paths pointing to the same SMB server
/// (case-insensitive hostname match), making them eligible for `FSCTL_SRV_COPYCHUNK_WRITE`.
pub fn same_unc_server(source_path: &str, destination_path: &str) -> bool {
    match (
        extract_unc_server(source_path),
        extract_unc_server(destination_path),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// Attempts an SMB 2/3 server-side zero-copy offload (`FSCTL_SRV_REQUEST_RESUME_KEY` +
/// `FSCTL_SRV_COPYCHUNK_WRITE`) between two UNC paths on the same server.
///
/// Returns `Ok(true)` when the entire file was offloaded server-side, `Ok(false)` when the server
/// or filesystem does not support server-side copy (or when cancelled before completion, with any
/// partial destination removed), so the caller can fall back cleanly to normal streaming copy.
pub fn try_smb_server_side_copy(
    source_path: &str,
    destination_path: &str,
    file_size: u64,
    cancel: &std::sync::atomic::AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<bool, String> {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, SetEndOfFile, SetFilePointerEx, CREATE_NEW, FILE_BEGIN,
        FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use crate::core::handle::ScopedHandle;

    if file_size == 0 || !same_unc_server(source_path, destination_path) {
        return Ok(false);
    }
    let Ok(exact_size_i64) = i64::try_from(file_size) else {
        return Ok(false);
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
        Err(_) => return Ok(false),
    };

    // Request 24-byte opaque resume key from the SMB server for the source handle.
    let mut resume_resp = SrvRequestResumeKeyResponse::default();
    let mut bytes_returned = 0u32;
    let key_ok = unsafe {
        DeviceIoControl(
            src_handle.get(),
            FSCTL_SRV_REQUEST_RESUME_KEY,
            None,
            0,
            Some(&mut resume_resp as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<SrvRequestResumeKeyResponse>() as u32,
            Some(&mut bytes_returned),
            None,
        )
    };
    if key_ok.is_err() || bytes_returned < 24 {
        return Ok(false);
    }

    let dst_res = unsafe {
        CreateFileW(
            PCWSTR::from_raw(dst_wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_NEW,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE(std::ptr::null_mut()),
        )
    };
    let mut dst_handle = match dst_res {
        Ok(h) => ScopedHandle::new(h),
        Err(_) => return Ok(false),
    };

    // Pre-allocate destination size on the server.
    let prealloc_ok = unsafe {
        SetFilePointerEx(dst_handle.get(), exact_size_i64, None, FILE_BEGIN).is_ok()
            && SetEndOfFile(dst_handle.get()).is_ok()
    };
    if !prealloc_ok {
        dst_handle.reset(INVALID_HANDLE_VALUE);
        let _ = unsafe { DeleteFileW(PCWSTR::from_raw(dst_wide.as_ptr())) };
        return Ok(false);
    }

    let mut offset: u64 = 0;
    while offset < file_size {
        if cancel.load(Ordering::Relaxed) {
            dst_handle.reset(INVALID_HANDLE_VALUE);
            let _ = unsafe { DeleteFileW(PCWSTR::from_raw(dst_wide.as_ptr())) };
            return Err("SMB server-side copy cancelled".to_string());
        }

        let mut req = SrvCopyChunkCopy {
            source_key: resume_resp.resume_key,
            chunk_count: 0,
            reserved: 0,
            chunks: [SrvCopyChunk::default(); SMB_COPYCHUNK_BATCH],
        };
        let mut batch_bytes: u64 = 0;
        let mut cur = offset;
        for slot in req.chunks.iter_mut() {
            if cur >= file_size {
                break;
            }
            let len = (file_size - cur).min(SMB_COPYCHUNK_SIZE as u64) as u32;
            *slot = SrvCopyChunk {
                source_offset: cur as i64,
                target_offset: cur as i64,
                length: len,
                reserved: 0,
            };
            req.chunk_count += 1;
            cur += len as u64;
            batch_bytes += len as u64;
        }

        let in_len = 32 + (req.chunk_count as usize) * std::mem::size_of::<SrvCopyChunk>();
        let mut resp = SrvCopyChunkResponse::default();
        let mut resp_bytes = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                dst_handle.get(),
                FSCTL_SRV_COPYCHUNK_WRITE,
                Some(&req as *const _ as *const std::ffi::c_void),
                in_len as u32,
                Some(&mut resp as *mut _ as *mut std::ffi::c_void),
                std::mem::size_of::<SrvCopyChunkResponse>() as u32,
                Some(&mut resp_bytes),
                None,
            )
        };
        if ok.is_err() || resp.total_bytes_written == 0 {
            dst_handle.reset(INVALID_HANDLE_VALUE);
            let _ = unsafe { DeleteFileW(PCWSTR::from_raw(dst_wide.as_ptr())) };
            return Ok(false);
        }

        let advanced = (resp.total_bytes_written as u64).min(batch_bytes);
        offset += advanced;
        on_progress(offset);
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_volume_supports_block_cloning_does_not_panic() {
        let _ = volume_supports_block_cloning(r"C:\");
    }

    #[test]
    fn same_unc_server_matches_standard_and_extended_unc_paths() {
        assert!(same_unc_server(
            r"\\NAS01\shareA\a.bin",
            r"\\nas01\shareB\b.bin"
        ));
        assert!(same_unc_server(
            r"\\?\UNC\NAS01\shareA\a.bin",
            r"\\NAS01\shareB\b.bin"
        ));
        assert!(!same_unc_server(
            r"\\NAS01\shareA\a.bin",
            r"\\NAS02\shareA\b.bin"
        ));
        assert!(!same_unc_server(r"C:\temp\a.bin", r"C:\temp\b.bin"));
        assert!(!same_unc_server(r"\\?\C:\temp\a.bin", r"\\?\C:\temp\b.bin"));
    }

    #[test]
    fn smb_server_side_copy_returns_false_cleanly_for_local_paths() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let res = try_smb_server_side_copy(
            r"C:\nonexistent_src.bin",
            r"C:\nonexistent_dst.bin",
            4096,
            &cancel,
            |_| {},
        );
        assert_eq!(res, Ok(false));
    }
}
