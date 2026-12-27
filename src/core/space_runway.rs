//! Pre-transfer destination space runway calculator (`used` / `queued` / `free` breakdown).
//!
//! Strictly UI-free (`src/core/`). Queries `GetDiskFreeSpaceExW` on local and UNC destinations
//! so the Composer can show an honest 3-segment Space Runway bar before the user starts copying.

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

use crate::core::browser::format_bytes;

/// Computed capacity breakdown for a target destination volume.
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceRunway {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub queued_bytes: u64,
    pub deficit_bytes: u64,
    /// Fraction of volume already used (`0.0..=1.0`).
    pub used01: f32,
    /// Fraction of volume this queued transfer will occupy (`0.0..=1.0`).
    pub transfer01: f32,
    /// `true` when `queued_bytes > free_bytes`.
    pub insufficient: bool,
}

impl SpaceRunway {
    /// Builds a `SpaceRunway` from explicit volume metrics (pure, unit-testable).
    pub fn from_metrics(total_bytes: u64, free_bytes: u64, queued_bytes: u64) -> Self {
        let total = total_bytes.max(1);
        let free = free_bytes.min(total);
        let used = total.saturating_sub(free);
        let deficit = queued_bytes.saturating_sub(free);
        let used01 = (used as f64 / total as f64).clamp(0.0, 1.0) as f32;
        let transfer01 = (queued_bytes as f64 / total as f64).clamp(0.0, 1.0 - used01 as f64) as f32;
        Self {
            total_bytes,
            used_bytes: used,
            free_bytes: free,
            queued_bytes,
            deficit_bytes: deficit,
            used01,
            transfer01,
            insufficient: deficit > 0,
        }
    }

    /// Human-readable single-line runway summary suitable for the Composer header/footer.
    pub fn summary_text(&self, ok_label: &str, low_label: &str) -> String {
        if self.insufficient {
            format!(
                "{}: {} (-{}) · {} {}",
                low_label,
                format_bytes(self.queued_bytes),
                format_bytes(self.deficit_bytes),
                format_bytes(self.free_bytes),
                ok_label
            )
        } else {
            format!(
                "{}: {} · {} / {}",
                ok_label,
                format_bytes(self.free_bytes),
                format_bytes(self.queued_bytes),
                format_bytes(self.total_bytes)
            )
        }
    }
}

/// Queries volume space for `destination_path` (local drive or `\\server\share`) and computes
/// its [`SpaceRunway`] for `queued_bytes`. Returns `None` for non-filesystem URLs (`ftp://`, etc.).
pub fn compute_space_runway(destination_path: &str, queued_bytes: u64) -> Option<SpaceRunway> {
    let trimmed = destination_path.trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return None;
    }
    // Walk up until we find an existing directory (so new destination subfolders still resolve their drive)
    let mut probe = std::path::PathBuf::from(trimmed);
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    let query_str = if probe.as_os_str().is_empty() {
        trimmed.to_owned()
    } else {
        probe.to_string_lossy().into_owned()
    };
    let wide: Vec<u16> = query_str.encode_utf16().chain(std::iter::once(0)).collect();
    let mut free_avail: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16; out pointers are valid stack locals.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR::from_raw(wide.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total_bytes),
            Some(&mut total_free),
        )
        .is_ok()
    };
    if !ok || total_bytes == 0 {
        return None;
    }
    Some(SpaceRunway::from_metrics(total_bytes, free_avail, queued_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_runway_detects_sufficient_and_deficit() {
        let ok = SpaceRunway::from_metrics(1_000_000, 400_000, 100_000);
        assert!(!ok.insufficient);
        assert_eq!(ok.deficit_bytes, 0);
        assert!((ok.used01 - 0.6).abs() < 0.001);
        assert!((ok.transfer01 - 0.1).abs() < 0.001);

        let low = SpaceRunway::from_metrics(1_000_000, 200_000, 350_000);
        assert!(low.insufficient);
        assert_eq!(low.deficit_bytes, 150_000);
        assert!(low.summary_text("Free", "Low").contains("Low"));
    }

    #[test]
    fn ignores_remote_urls_and_resolves_system_drive() {
        assert!(compute_space_runway("sftp://host/path", 1024).is_none());
        let sys = compute_space_runway("C:\\", 1024);
        assert!(sys.is_some());
    }
}
