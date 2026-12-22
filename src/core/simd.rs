//! Runtime-dispatched SIMD kernels (AVX2 / SSE2 with scalar fallback).
//!
//! All SIMD paths are selected at runtime via `is_x86_feature_detected!` so the binary
//! remains 100% compatible with baseline x86_64 SSE2 CPUs (Windows 7 SP1+) while achieving
//! 256-bit AVX2 throughput on modern processors.

use std::sync::atomic::{AtomicU64, Ordering};

static SIMD_DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);

/// Returns total runtime-dispatched SIMD kernel invocations (for live DEV HUD telemetry).
pub fn simd_dispatch_count() -> u64 {
    SIMD_DISPATCH_COUNT.load(Ordering::Relaxed)
}

/// Compares two byte slices and returns `None` if identical, or `Some(offset)` for the
/// first differing byte index (or `min(a.len(), b.len())` if lengths differ).
pub fn compare_blocks_simd(a: &[u8], b: &[u8]) -> Option<usize> {
    SIMD_DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);
    let common = a.len().min(b.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability verified at runtime above.
            if let Some(idx) = unsafe { compare_blocks_avx2(&a[..common], &b[..common]) } {
                return Some(idx);
            }
            return (a.len() != b.len()).then_some(common);
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: SSE2 availability verified at runtime above.
            if let Some(idx) = unsafe { compare_blocks_sse2(&a[..common], &b[..common]) } {
                return Some(idx);
            }
            return (a.len() != b.len()).then_some(common);
        }
    }
    if let Some(idx) = compare_blocks_scalar(&a[..common], &b[..common]) {
        return Some(idx);
    }
    (a.len() != b.len()).then_some(common)
}

/// Returns `true` if every byte in `buf` is `0`.
pub fn is_all_zero_simd(buf: &[u8]) -> bool {
    SIMD_DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability verified at runtime above.
            return unsafe { is_all_zero_avx2(buf) };
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: SSE2 availability verified at runtime above.
            return unsafe { is_all_zero_sse2(buf) };
        }
    }
    buf.iter().all(|&b| b == 0)
}

fn compare_blocks_scalar(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    for i in 0..len {
        if a[i] != b[i] {
            return Some(i);
        }
    }
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn compare_blocks_avx2(a: &[u8], b: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = a.len().min(b.len());
    let mut i = 0usize;
    let pa = a.as_ptr();
    let pb = b.as_ptr();

    while i + 32 <= len {
        let va = _mm256_loadu_si256(pa.add(i) as *const __m256i);
        let vb = _mm256_loadu_si256(pb.add(i) as *const __m256i);
        let eq = _mm256_cmpeq_epi8(va, vb);
        let mask = _mm256_movemask_epi8(eq) as u32;
        if mask != 0xFFFF_FFFF {
            let diff_bit = (!mask).trailing_zeros() as usize;
            return Some(i + diff_bit);
        }
        i += 32;
    }

    while i < len {
        if *pa.add(i) != *pb.add(i) {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
unsafe fn compare_blocks_sse2(a: &[u8], b: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = a.len().min(b.len());
    let mut i = 0usize;
    let pa = a.as_ptr();
    let pb = b.as_ptr();

    while i + 16 <= len {
        let va = _mm_loadu_si128(pa.add(i) as *const __m128i);
        let vb = _mm_loadu_si128(pb.add(i) as *const __m128i);
        let eq = _mm_cmpeq_epi8(va, vb);
        let mask = _mm_movemask_epi8(eq) as u32;
        if mask != 0xFFFF {
            let diff_bit = (!mask & 0xFFFF).trailing_zeros() as usize;
            return Some(i + diff_bit);
        }
        i += 16;
    }

    while i < len {
        if *pa.add(i) != *pb.add(i) {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn is_all_zero_avx2(buf: &[u8]) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = buf.len();
    let mut i = 0usize;
    let p = buf.as_ptr();
    while i + 32 <= len {
        let v = _mm256_loadu_si256(p.add(i) as *const __m256i);
        if _mm256_testz_si256(v, v) == 0 {
            return false;
        }
        i += 32;
    }
    while i < len {
        if *p.add(i) != 0 {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
unsafe fn is_all_zero_sse2(buf: &[u8]) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = buf.len();
    let mut i = 0usize;
    let p = buf.as_ptr();
    let zero = _mm_setzero_si128();
    while i + 16 <= len {
        let v = _mm_loadu_si128(p.add(i) as *const __m128i);
        let eq = _mm_cmpeq_epi8(v, zero);
        if _mm_movemask_epi8(eq) != 0xFFFF {
            return false;
        }
        i += 16;
    }
    while i < len {
        if *p.add(i) != 0 {
            return false;
        }
        i += 1;
    }
    true
}

/// Computes CRC32C (Castagnoli, RFC 3720) with runtime-dispatched SSE4.2 hardware acceleration
/// and a scalar fallback for older CPUs (Windows 7 SP1 SSE2 compatible).
pub fn crc32c_simd(initial: u32, data: &[u8]) -> u32 {
    SIMD_DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("sse4.2") {
            // SAFETY: SSE4.2 availability verified at runtime above.
            return unsafe { crc32c_sse42(initial, data) };
        }
    }
    crc32c_scalar(initial, data)
}

fn crc32c_scalar(initial: u32, data: &[u8]) -> u32 {
    const POLY: u32 = 0x82F6_3B78;
    let mut crc = !initial;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (POLY & mask);
        }
    }
    !crc
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_sse42(initial: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let mut crc = !initial;
    let mut i = 0usize;
    let len = data.len();
    let ptr = data.as_ptr();

    #[cfg(target_arch = "x86_64")]
    {
        let mut crc64 = u64::from(crc);
        while i + 8 <= len {
            let word = (ptr.add(i) as *const u64).read_unaligned();
            crc64 = _mm_crc32_u64(crc64, word);
            i += 8;
        }
        crc = crc64 as u32;
    }

    while i + 4 <= len {
        let word = (ptr.add(i) as *const u32).read_unaligned();
        crc = _mm_crc32_u32(crc, word);
        i += 4;
    }

    while i < len {
        crc = _mm_crc32_u8(crc, *ptr.add(i));
        i += 1;
    }

    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_blocks_simd_matches_scalar_across_offsets() {
        let base: Vec<u8> = (0..1027).map(|i| (i % 251) as u8).collect();
        let mut modified = base.clone();
        assert_eq!(compare_blocks_simd(&base, &modified), None);

        for pos in [0usize, 1, 15, 16, 31, 32, 33, 63, 64, 511, 1023, 1026] {
            modified[pos] ^= 0x5A;
            assert_eq!(compare_blocks_simd(&base, &modified), Some(pos));
            modified[pos] ^= 0x5A;
        }

        // Unaligned slices
        assert_eq!(compare_blocks_simd(&base[3..], &modified[3..]), None);
        modified[40] ^= 1;
        assert_eq!(compare_blocks_simd(&base[3..], &modified[3..]), Some(37));
    }

    #[test]
    fn is_all_zero_simd_detects_nonzero_bytes() {
        let mut buf = vec![0u8; 259];
        assert!(is_all_zero_simd(&buf));
        for pos in [0usize, 15, 16, 31, 32, 128, 258] {
            buf[pos] = 1;
            assert!(!is_all_zero_simd(&buf));
            buf[pos] = 0;
        }
    }

    #[test]
    fn crc32c_simd_matches_rfc3720_and_scalar() {
        assert_eq!(crc32c_simd(0, b"123456789"), 0xE306_9283);
        assert_eq!(crc32c_scalar(0, b"123456789"), 0xE306_9283);
        let data: Vec<u8> = (0..517).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
        for start in 0..9 {
            let slice = &data[start..];
            assert_eq!(crc32c_simd(0, slice), crc32c_scalar(0, slice));
            // Incremental chaining matches one-shot.
            let mid = slice.len() / 2;
            let chained = crc32c_simd(crc32c_simd(0, &slice[..mid]), &slice[mid..]);
            assert_eq!(chained, crc32c_simd(0, slice));
        }
    }
}
