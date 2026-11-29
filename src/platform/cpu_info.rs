//! Runtime CPU cache topology and SIMD instruction-set detection (`src/platform/cpu_info.rs`).
//!
//! Uses `GetLogicalProcessorInformationEx(RelationCache)` (Windows 7 SP1+) and runtime
//! `is_x86_feature_detected!` so the shipped binary stays 100% compatible with older SSE2-only
//! CPUs while unlocking AVX2 / AVX acceleration and large-L3-cache buffer tuning (e.g. AMD X3D
//! 64-128 MB L3 or high-L3 Intel/Xeon processors) on modern hardware.

use std::sync::OnceLock;

/// Highest runtime-supported x86_64 SIMD instruction set level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SimdLevel {
    Scalar,
    Sse2,
    Avx,
    Avx2,
}

impl SimdLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Avx2 => "AVX2",
            Self::Avx => "AVX",
            Self::Sse2 => "SSE2",
            Self::Scalar => "Scalar",
        }
    }
}

/// Detected runtime CPU capabilities and cache hierarchy.
#[derive(Debug, Clone, Copy)]
pub struct CpuCapabilities {
    pub logical_cores: usize,
    pub simd: SimdLevel,
    /// Largest single L1 data cache size in bytes.
    pub l1_bytes: usize,
    /// Largest single L2 cache size in bytes.
    pub l2_bytes: usize,
    /// Total unique L3 cache size across cache groups in bytes.
    pub l3_total_bytes: usize,
    /// Largest single shared L3 cache slice (CCX / package) in bytes.
    pub l3_max_slice_bytes: usize,
    /// True on large-cache CPUs (e.g. AMD X3D / server CPUs with >= 32 MB L3).
    pub is_large_cache: bool,
}

impl CpuCapabilities {
    /// Recommends an L3-aware copy/verify buffer size in bytes.
    /// Large-cache CPUs (>= 64 MB L3) benefit from larger streaming buffers (8 MB) without
    /// evicting hot working sets; mid-L3 CPUs (>= 16 MB) use 4 MB; smaller CPUs use 1 MB.
    pub fn recommended_l3_buffer_bytes(&self) -> usize {
        if self.l3_total_bytes >= 64 * 1024 * 1024 {
            8 * 1024 * 1024
        } else if self.l3_total_bytes >= 16 * 1024 * 1024 {
            4 * 1024 * 1024
        } else {
            1024 * 1024
        }
    }

    /// Compact summary string for the Developer HUD and Debug Console.
    pub fn hud_summary(&self) -> String {
        if self.l3_total_bytes > 0 {
            let l3_mb = self.l3_total_bytes as f64 / (1024.0 * 1024.0);
            if self.is_large_cache {
                format!(
                    "{} · {}T · L3 {:.0} MB (Large-Cache)",
                    self.simd.label(),
                    self.logical_cores,
                    l3_mb
                )
            } else {
                format!(
                    "{} · {}T · L3 {:.0} MB",
                    self.simd.label(),
                    self.logical_cores,
                    l3_mb
                )
            }
        } else {
            format!("{} · {}T", self.simd.label(), self.logical_cores)
        }
    }
}

static CPU_CAPS: OnceLock<CpuCapabilities> = OnceLock::new();

/// Returns cached runtime CPU topology, L1/L2/L3 cache sizes, and SIMD level.
pub fn cpu_capabilities() -> &'static CpuCapabilities {
    CPU_CAPS.get_or_init(detect_cpu_capabilities)
}

fn detect_simd_level() -> SimdLevel {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            return SimdLevel::Avx2;
        }
        if std::arch::is_x86_feature_detected!("avx") {
            return SimdLevel::Avx;
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            return SimdLevel::Sse2;
        }
    }
    SimdLevel::Scalar
}

fn detect_cache_sizes() -> (usize, usize, usize, usize) {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };

    let mut len: u32 = 0;
    // First call queries the required buffer size.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationCache, None, &mut len) };
    if len == 0 {
        return (0, 0, 0, 0);
    }

    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationCache,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
    };
    if ok.is_err() {
        return (0, 0, 0, 0);
    }

    let mut l1_max = 0usize;
    let mut l2_max = 0usize;
    let mut l3_total = 0usize;
    let mut l3_max = 0usize;

    let mut offset = 0usize;
    let valid_len = (len as usize).min(buf.len());
    while offset + std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= valid_len {
        let info = unsafe {
            &*(buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
        };
        if info.Size == 0 || offset + info.Size as usize > valid_len {
            break;
        }
        if info.Relationship == RelationCache {
            let cache = unsafe { info.Anonymous.Cache };
            let sz = cache.CacheSize as usize;
            match cache.Level {
                1 => {
                    if sz > l1_max {
                        l1_max = sz;
                    }
                }
                2 => {
                    if sz > l2_max {
                        l2_max = sz;
                    }
                }
                3 => {
                    l3_total = l3_total.saturating_add(sz);
                    if sz > l3_max {
                        l3_max = sz;
                    }
                }
                _ => {}
            }
        }
        offset += info.Size as usize;
    }

    (l1_max, l2_max, l3_total, l3_max)
}

fn detect_cpu_capabilities() -> CpuCapabilities {
    let logical_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let simd = detect_simd_level();
    let (l1_bytes, l2_bytes, l3_total_bytes, l3_max_slice_bytes) = detect_cache_sizes();
    let is_large_cache = l3_total_bytes >= 32 * 1024 * 1024;
    CpuCapabilities {
        logical_cores,
        simd,
        l1_bytes,
        l2_bytes,
        l3_total_bytes,
        l3_max_slice_bytes,
        is_large_cache,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_capabilities_detects_valid_profile() {
        let caps = cpu_capabilities();
        assert!(caps.logical_cores >= 1);
        #[cfg(target_arch = "x86_64")]
        assert!(caps.simd >= SimdLevel::Sse2);
        assert!(caps.recommended_l3_buffer_bytes() >= 1024 * 1024);
        let summary = caps.hud_summary();
        assert!(!summary.is_empty());
    }
}
