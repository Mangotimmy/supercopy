//! Zero-Dependency Native Windows Compression (`ntdll.dll`) with Smart Skip
//! (`src/net_transfer/ntdll_compress.rs`).
//!
//! Dynamically resolves `RtlGetCompressionWorkSpaceSize`, `RtlCompressBuffer`, and
//! `RtlDecompressBuffer` from `ntdll.dll` at runtime:
//! - Uses `COMPRESSION_FORMAT_XPRESS` on Windows 8+ when supported, falling back cleanly
//!   to `COMPRESSION_FORMAT_LZNT1` on Windows 7 SP1.
//! - Zero external crates, 0 KB binary bloat, reusable workspace buffers (no per-chunk
//!   heap churn in hot loops).
//! - Built-in Smart Skip bypasses already-compressed extensions and incompressible data
//!   (when the first 64 KiB sample yields less than the minimum savings threshold).

use std::path::Path;
use std::sync::OnceLock;
use windows::core::{s, w};
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// `COMPRESSION_FORMAT_LZNT1` — supported on Windows 7 SP1 through Windows 11.
pub const COMPRESSION_FORMAT_LZNT1: u16 = 0x0002;
/// `COMPRESSION_FORMAT_XPRESS` — faster LZ77 engine supported on Windows 8+.
pub const COMPRESSION_FORMAT_XPRESS: u16 = 0x0003;
/// `COMPRESSION_ENGINE_STANDARD`.
pub const COMPRESSION_ENGINE_STANDARD: u16 = 0x0000;

/// Sample window size for smart-skip compressibility probing (64 KiB).
pub const SMART_SKIP_SAMPLE_BYTES: usize = 64 * 1024;

/// Default minimum size reduction percentage required to transmit compressed data (12%).
pub const DEFAULT_MIN_SAVINGS_PCT: u32 = 12;

/// Wire flag stored in compressed chunk/batch headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CompressionFlag {
    Raw = 0,
    Lznt1 = 1,
    Xpress = 2,
}

impl CompressionFlag {
    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            0 => Ok(Self::Raw),
            1 => Ok(Self::Lznt1),
            2 => Ok(Self::Xpress),
            other => Err(format!("Unknown compression flag: 0x{other:02X}")),
        }
    }

    pub fn format_id(self) -> Option<u16> {
        match self {
            Self::Raw => None,
            Self::Lznt1 => Some(COMPRESSION_FORMAT_LZNT1),
            Self::Xpress => Some(COMPRESSION_FORMAT_XPRESS),
        }
    }
}

type RtlGetCompressionWorkSpaceSizeFn = unsafe extern "system" fn(
    compression_format_and_engine: u16,
    compress_buffer_work_space_size: *mut u32,
    compress_fragment_work_space_size: *mut u32,
) -> NTSTATUS;

type RtlCompressBufferFn = unsafe extern "system" fn(
    compression_format_and_engine: u16,
    uncompressed_buffer: *const u8,
    uncompressed_buffer_size: u32,
    compressed_buffer: *mut u8,
    compressed_buffer_size: u32,
    uncompressed_chunk_size: u32,
    final_compressed_size: *mut u32,
    work_space: *mut core::ffi::c_void,
) -> NTSTATUS;

type RtlDecompressBufferFn = unsafe extern "system" fn(
    compression_format: u16,
    uncompressed_buffer: *mut u8,
    uncompressed_buffer_size: u32,
    compressed_buffer: *const u8,
    compressed_buffer_size: u32,
    final_uncompressed_size: *mut u32,
) -> NTSTATUS;

struct NtdllCompressionApi {
    get_ws_size: RtlGetCompressionWorkSpaceSizeFn,
    compress: RtlCompressBufferFn,
    decompress: RtlDecompressBufferFn,
    preferred_flag: CompressionFlag,
    preferred_ws_size: usize,
    lznt1_ws_size: usize,
}

// SAFETY: Function pointers inside `ntdll.dll` are process-global and thread-safe.
unsafe impl Send for NtdllCompressionApi {}
unsafe impl Sync for NtdllCompressionApi {}

static NTDLL_API: OnceLock<Option<NtdllCompressionApi>> = OnceLock::new();

fn query_workspace_size(
    get_ws_size: RtlGetCompressionWorkSpaceSizeFn,
    format: u16,
) -> Option<usize> {
    let mut buf_ws: u32 = 0;
    let mut frag_ws: u32 = 0;
    let status = unsafe {
        get_ws_size(
            format | COMPRESSION_ENGINE_STANDARD,
            &mut buf_ws,
            &mut frag_ws,
        )
    };
    if status.0 >= 0 && buf_ws > 0 {
        Some(buf_ws as usize)
    } else {
        None
    }
}

fn load_ntdll_api() -> Option<&'static NtdllCompressionApi> {
    NTDLL_API
        .get_or_init(|| unsafe {
            let module = GetModuleHandleW(w!("ntdll.dll"))
                .or_else(|_| LoadLibraryW(w!("ntdll.dll")))
                .ok()?;
            let p_ws = GetProcAddress(module, s!("RtlGetCompressionWorkSpaceSize"))?;
            let p_comp = GetProcAddress(module, s!("RtlCompressBuffer"))?;
            let p_decomp = GetProcAddress(module, s!("RtlDecompressBuffer"))?;

            let get_ws_size: RtlGetCompressionWorkSpaceSizeFn = core::mem::transmute(p_ws);
            let compress: RtlCompressBufferFn = core::mem::transmute(p_comp);
            let decompress: RtlDecompressBufferFn = core::mem::transmute(p_decomp);

            let lznt1_ws_size = query_workspace_size(get_ws_size, COMPRESSION_FORMAT_LZNT1)?;
            // Probe Win8+ XPRESS; seamlessly stay on LZNT1 on Windows 7 SP1.
            let (preferred_flag, preferred_ws_size) =
                match query_workspace_size(get_ws_size, COMPRESSION_FORMAT_XPRESS) {
                    Some(xpress_ws) => (CompressionFlag::Xpress, xpress_ws),
                    None => (CompressionFlag::Lznt1, lznt1_ws_size),
                };

            Some(NtdllCompressionApi {
                get_ws_size,
                compress,
                decompress,
                preferred_flag,
                preferred_ws_size,
                lznt1_ws_size,
            })
        })
        .as_ref()
}

/// Returns `true` when `ntdll.dll` native compression is available on this system.
pub fn is_available() -> bool {
    load_ntdll_api().is_some()
}

/// Returns the preferred compression algorithm detected for this Windows version
/// (`Xpress` on Win8+, `Lznt1` on Win7 SP1, or `Raw` if unavailable).
pub fn preferred_compression_flag() -> CompressionFlag {
    load_ntdll_api()
        .map(|api| api.preferred_flag)
        .unwrap_or(CompressionFlag::Raw)
}

/// Returns `true` if `path`'s extension is already compressed and should bypass `ntdll` compression.
pub fn should_skip_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "zip"
            | "7z"
            | "rar"
            | "gz"
            | "bz2"
            | "xz"
            | "zst"
            | "lz4"
            | "cab"
            | "mp4"
            | "mkv"
            | "mov"
            | "webm"
            | "avi"
            | "m4v"
            | "mp3"
            | "aac"
            | "ogg"
            | "opus"
            | "m4a"
            | "jpg"
            | "jpeg"
            | "png"
            | "webp"
            | "heic"
            | "gif"
            | "avif"
    )
}

/// Reusable `ntdll.dll` compressor that keeps its workspace allocation across chunks/batches.
pub struct NtdllCompressor {
    workspace: Vec<u8>,
    scratch_out: Vec<u8>,
}

impl Default for NtdllCompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl NtdllCompressor {
    pub fn new() -> Self {
        let ws_len = load_ntdll_api()
            .map(|api| api.preferred_ws_size.max(api.lznt1_ws_size))
            .unwrap_or(0);
        Self {
            workspace: vec![0u8; ws_len],
            scratch_out: Vec::new(),
        }
    }

    /// Compresses `input` using a specific [`CompressionFlag`] (`Lznt1` or `Xpress`).
    /// Returns `Ok(Some(compressed_len))` written into `out`, or `Ok(None)` if the compressed
    /// representation does not fit into `out` (incompressible).
    pub fn compress_with_flag(
        &mut self,
        flag: CompressionFlag,
        input: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, String> {
        let Some(format) = flag.format_id() else {
            out.clear();
            out.extend_from_slice(input);
            return Ok(true);
        };
        if input.is_empty() {
            out.clear();
            return Ok(false);
        }
        let Some(api) = load_ntdll_api() else {
            return Ok(false);
        };
        let ws_needed = match flag {
            CompressionFlag::Lznt1 => api.lznt1_ws_size,
            CompressionFlag::Xpress => {
                query_workspace_size(api.get_ws_size, COMPRESSION_FORMAT_XPRESS).unwrap_or(0)
            }
            CompressionFlag::Raw => 0,
        };
        if ws_needed == 0 {
            return Ok(false);
        }
        if self.workspace.len() < ws_needed {
            self.workspace.resize(ws_needed, 0);
        }

        // Only allocate up to `input.len()` because we never want inflated output.
        out.resize(input.len(), 0);
        let mut final_size: u32 = 0;
        let status = unsafe {
            (api.compress)(
                format | COMPRESSION_ENGINE_STANDARD,
                input.as_ptr(),
                input.len() as u32,
                out.as_mut_ptr(),
                out.len() as u32,
                4096,
                &mut final_size,
                self.workspace.as_mut_ptr() as *mut core::ffi::c_void,
            )
        };
        if status.0 >= 0 && (final_size as usize) < input.len() {
            out.truncate(final_size as usize);
            Ok(true)
        } else {
            out.clear();
            Ok(false)
        }
    }

    /// Compresses `input` with Smart Skip:
    /// - If `min_savings_pct` is not achieved (compressed size exceeds `100 - min_savings_pct`%
    ///   of `input.len()`), returns `(CompressionFlag::Raw, input.to_vec())`.
    /// - For payloads larger than `SMART_SKIP_SAMPLE_BYTES`, probes the first 64 KiB first so
    ///   incompressible chunks bail out in microseconds.
    pub fn compress_smart(
        &mut self,
        input: &[u8],
        min_savings_pct: u32,
    ) -> (CompressionFlag, Vec<u8>) {
        let Some(api) = load_ntdll_api() else {
            return (CompressionFlag::Raw, input.to_vec());
        };
        if input.len() < 128 {
            return (CompressionFlag::Raw, input.to_vec());
        }
        let max_keep_ratio = 100u64.saturating_sub(min_savings_pct.min(90) as u64);
        let flag = api.preferred_flag;

        // Fast 64 KiB sample probe for large inputs
        if input.len() > SMART_SKIP_SAMPLE_BYTES {
            let sample = &input[..SMART_SKIP_SAMPLE_BYTES];
            let mut probe_out = Vec::new();
            let probe_ok = self
                .compress_with_flag(flag, sample, &mut probe_out)
                .unwrap_or(false);
            if !probe_ok || (probe_out.len() as u64 * 100) > (sample.len() as u64 * max_keep_ratio)
            {
                return (CompressionFlag::Raw, input.to_vec());
            }
        }

        let mut compressed = core::mem::take(&mut self.scratch_out);
        let ok = self
            .compress_with_flag(flag, input, &mut compressed)
            .unwrap_or(false);
        if ok && (compressed.len() as u64 * 100) <= (input.len() as u64 * max_keep_ratio) {
            return (flag, compressed);
        }
        self.scratch_out = compressed;
        (CompressionFlag::Raw, input.to_vec())
    }
}

/// Decompresses `compressed` according to `flag` into a buffer of exact `expected_uncompressed_len`.
pub fn decompress_buffer(
    flag: CompressionFlag,
    compressed: &[u8],
    expected_uncompressed_len: usize,
) -> Result<Vec<u8>, String> {
    let Some(format) = flag.format_id() else {
        if compressed.len() != expected_uncompressed_len {
            return Err(format!(
                "Raw payload length mismatch: expected {}, got {}",
                expected_uncompressed_len,
                compressed.len()
            ));
        }
        return Ok(compressed.to_vec());
    };
    if expected_uncompressed_len == 0 {
        return Ok(Vec::new());
    }
    const MAX_DECOMPRESS_BYTES: usize = 16 * 1024 * 1024;
    if expected_uncompressed_len > MAX_DECOMPRESS_BYTES {
        return Err(format!(
            "Decompression length {} exceeds maximum allowed {} bytes",
            expected_uncompressed_len, MAX_DECOMPRESS_BYTES
        ));
    }
    let api = load_ntdll_api()
        .ok_or_else(|| "ntdll.dll compression API unavailable on this system".to_string())?;

    let mut out = vec![0u8; expected_uncompressed_len];
    let mut final_size: u32 = 0;
    let status = unsafe {
        (api.decompress)(
            format,
            out.as_mut_ptr(),
            out.len() as u32,
            compressed.as_ptr(),
            compressed.len() as u32,
            &mut final_size,
        )
    };
    if status.0 < 0 {
        return Err(format!(
            "RtlDecompressBuffer({:?}) failed with NTSTATUS 0x{:08X}",
            flag, status.0 as u32
        ));
    }
    if final_size as usize != expected_uncompressed_len {
        return Err(format!(
            "RtlDecompressBuffer length mismatch: expected {}, got {}",
            expected_uncompressed_len, final_size
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntdll_lznt1_and_preferred_roundtrip() {
        assert!(is_available(), "ntdll.dll compression must be available on Windows");
        let mut comp = NtdllCompressor::new();
        let text = "SuperCopy WAN fast native compression line 1234567890!\n".repeat(1500);
        let raw = text.as_bytes();

        // Explicit LZNT1 (Win7 SP1 baseline)
        let mut lznt1_out = Vec::new();
        assert!(comp
            .compress_with_flag(CompressionFlag::Lznt1, raw, &mut lznt1_out)
            .unwrap());
        assert!(lznt1_out.len() < raw.len() / 2);
        let restored = decompress_buffer(CompressionFlag::Lznt1, &lznt1_out, raw.len()).unwrap();
        assert_eq!(restored, raw);

        // Smart-skip preferred format (XPRESS on Win8+, LZNT1 on Win7)
        let (flag, packed) = comp.compress_smart(raw, DEFAULT_MIN_SAVINGS_PCT);
        assert_ne!(flag, CompressionFlag::Raw);
        assert!(packed.len() < raw.len() / 2);
        let restored2 = decompress_buffer(flag, &packed, raw.len()).unwrap();
        assert_eq!(restored2, raw);
    }

    #[test]
    fn smart_skip_bypasses_incompressible_data_and_compressed_extensions() {
        assert!(should_skip_extension(Path::new("movie.MP4")));
        assert!(should_skip_extension(Path::new("archive.7z")));
        assert!(should_skip_extension(Path::new("photo.jpg")));
        assert!(should_skip_extension(Path::new("bundle.zst")));
        assert!(!should_skip_extension(Path::new("main.rs")));
        assert!(!should_skip_extension(Path::new("data.json")));

        // Pseudo-random incompressible 128 KiB buffer
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut random_buf = vec![0u8; 128 * 1024];
        for b in &mut random_buf {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *b = (rng & 0xFF) as u8;
        }

        let mut comp = NtdllCompressor::new();
        let (flag, out) = comp.compress_smart(&random_buf, DEFAULT_MIN_SAVINGS_PCT);
        assert_eq!(flag, CompressionFlag::Raw);
        assert_eq!(out, random_buf);
    }
}
