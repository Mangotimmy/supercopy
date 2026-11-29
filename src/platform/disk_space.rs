//! Pre-Flight Free Space Verification & Safety Barrier.
//!
//! Queries destination drive capacity using `GetDiskFreeSpaceExW` to verify
//! that sufficient space exists before initiating multi-gigabyte batch transfers.

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

use crate::core::path_utils::{get_parent_directory, to_extended_path, to_wide};

fn query_free_space_direct(path: &str) -> Option<u64> {
    let extended = to_extended_path(path);
    let path_wide = to_wide(&extended);
    let mut free_bytes_available = 0u64;
    let mut total_number_of_bytes = 0u64;
    let mut total_number_of_free_bytes = 0u64;

    unsafe {
        let ok = GetDiskFreeSpaceExW(
            PCWSTR::from_raw(path_wide.as_ptr()),
            Some(&mut free_bytes_available),
            Some(&mut total_number_of_bytes),
            Some(&mut total_number_of_free_bytes),
        );
        if ok.is_ok() {
            Some(free_bytes_available)
        } else {
            None
        }
    }
}

/// Queries the caller-available free disk space in bytes for the specified directory or drive path,
/// walking up to the nearest existing ancestor when the destination folder has not been created yet.
pub fn get_available_free_space(path: &str) -> Option<u64> {
    let mut probe = path.trim().to_owned();
    for _ in 0..64 {
        if probe.is_empty() {
            break;
        }
        if let Some(free) = query_free_space_direct(&probe) {
            return Some(free);
        }
        let parent = get_parent_directory(&probe);
        if parent.is_empty() || parent == probe {
            break;
        }
        probe = parent;
    }
    let root = crate::core::fs_extra::volume_root(path);
    if !root.is_empty() {
        return query_free_space_direct(&root);
    }
    None
}

/// Verifies whether `destination_path` has at least `required_bytes` available.
/// Returns `Ok(())` or `Err((available, required))`.
pub fn check_disk_space_sufficiency(
    destination_path: &str,
    required_bytes: u64,
) -> Result<(), (u64, u64)> {
    if required_bytes == 0 {
        return Ok(());
    }
    match get_available_free_space(destination_path) {
        Some(available) => {
            if available >= required_bytes {
                Ok(())
            } else {
                Err((available, required_bytes))
            }
        }
        None => Ok(()), // Non-local or UNC share where quota cannot be queried
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_available_free_space_returns_valid_number_on_system_drive() {
        let free = get_available_free_space(r"C:\");
        assert!(free.is_some());
        assert!(free.unwrap() > 0);
    }
}
