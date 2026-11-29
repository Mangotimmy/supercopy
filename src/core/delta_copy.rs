//! Rsync-style delta block copy for large changed files (Feature #18).
//!
//! Uses a fast 32-bit rolling Adler-32 checksum paired with a strong SHA-256 block digest
//! (`crate::core::crypto_hash::Sha256`) to locate unchanged blocks in an existing destination
//! file — even when insertions or deletions shift block offsets — and reconstructs the updated
//! file atomically via a staging sibling.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::core::crypto_hash::Sha256;
use crate::core::path_utils::to_extended_path;

/// Default delta block size (4 KiB — balances table size and match granularity).
pub const DEFAULT_DELTA_BLOCK_SIZE: usize = 4096;

/// Rolling Adler-32 checksum (mod 65536 variant, standard rsync rolling hash).
#[derive(Debug, Clone, Copy)]
pub struct RollingChecksum {
    a: u32,
    b: u32,
    window: usize,
}

impl RollingChecksum {
    /// Computes the rolling checksum over an initial slice.
    pub fn from_slice(data: &[u8]) -> Self {
        let mut a: u32 = 0;
        let mut b: u32 = 0;
        let len = data.len();
        for (i, &byte) in data.iter().enumerate() {
            a = a.wrapping_add(byte as u32) & 0xFFFF;
            b = b.wrapping_add(((len - i) as u32).wrapping_mul(byte as u32)) & 0xFFFF;
        }
        Self { a, b, window: len }
    }

    /// Returns the packed 32-bit rolling checksum value.
    pub fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }

    /// Slides the window forward by 1 byte in O(1) time.
    pub fn roll(&mut self, out_byte: u8, in_byte: u8) {
        self.a = self
            .a
            .wrapping_sub(out_byte as u32)
            .wrapping_add(in_byte as u32)
            & 0xFFFF;
        self.b = self
            .b
            .wrapping_sub((self.window as u32).wrapping_mul(out_byte as u32))
            .wrapping_add(self.a)
            & 0xFFFF;
    }
}

/// Signature of one fixed-size block in the existing destination file.
#[derive(Debug, Clone)]
pub struct BlockSignature {
    pub offset: u64,
    pub len: usize,
    pub weak: u32,
    pub strong: [u8; 32],
}

/// One reconstruction instruction in a delta transfer plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaOp {
    /// Reuse `len` bytes from the existing destination file at `dest_offset`.
    CopyDestBlock { dest_offset: u64, len: usize },
    /// Write literal bytes from the source file.
    Literal { src_offset: u64, len: usize },
}

/// Summary statistics of a completed delta block copy.
#[derive(Debug, Clone, Default)]
pub struct DeltaStats {
    pub total_bytes: u64,
    pub reused_bytes: u64,
    pub literal_bytes: u64,
    pub blocks_reused: u64,
}

impl DeltaStats {
    /// Fraction of bytes reused from the existing destination (`0.0..=1.0`).
    pub fn savings_ratio(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            self.reused_bytes as f64 / self.total_bytes as f64
        }
    }
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

/// Builds a rolling+strong block signature index for an existing destination file.
pub fn compute_block_signatures(
    dest_path: &Path,
    block_size: usize,
) -> Result<Vec<BlockSignature>, String> {
    let bs = block_size.max(64);
    let ext = to_extended_path(&dest_path.to_string_lossy());
    let mut file = File::open(&ext).map_err(|e| format!("open dest {}: {e}", dest_path.display()))?;
    let mut sigs = Vec::new();
    let mut buf = vec![0u8; bs];
    let mut zero_sha256: Option<[u8; 32]> = None;
    let mut offset = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("read dest: {e}"))?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        let (weak, strong) = if n == bs && crate::core::simd::is_all_zero_simd(slice) {
            let h = *zero_sha256.get_or_insert_with(|| sha256_bytes(slice));
            (0u32, h)
        } else {
            (RollingChecksum::from_slice(slice).value(), sha256_bytes(slice))
        };
        sigs.push(BlockSignature {
            offset,
            len: n,
            weak,
            strong,
        });
        offset += n as u64;
    }
    Ok(sigs)
}

/// Computes a delta reconstruction plan for `src_data` given destination block `signatures`.
pub fn compute_delta_plan(
    src_data: &[u8],
    signatures: &[BlockSignature],
    block_size: usize,
) -> Vec<DeltaOp> {
    let bs = block_size.max(64);
    if src_data.is_empty() {
        return Vec::new();
    }
    if signatures.is_empty() || src_data.len() < bs {
        return vec![DeltaOp::Literal {
            src_offset: 0,
            len: src_data.len(),
        }];
    }

    let mut table: HashMap<u32, Vec<&BlockSignature>> = HashMap::new();
    for sig in signatures {
        if sig.len == bs {
            table.entry(sig.weak).or_default().push(sig);
        }
    }

    let mut ops: Vec<DeltaOp> = Vec::new();
    let mut pos = 0usize;
    let mut lit_start = 0usize;
    let mut rolling: Option<RollingChecksum> = None;
    let mut zero_sha256: Option<[u8; 32]> = None;

    while pos + bs <= src_data.len() {
        let rc = match rolling {
            Some(mut r) => {
                r.roll(src_data[pos - 1], src_data[pos + bs - 1]);
                r
            }
            None => RollingChecksum::from_slice(&src_data[pos..pos + bs]),
        };
        rolling = Some(rc);

        let mut matched_offset: Option<u64> = None;
        if let Some(cands) = table.get(&rc.value()) {
            let block = &src_data[pos..pos + bs];
            let strong = if rc.value() == 0 && crate::core::simd::is_all_zero_simd(block) {
                *zero_sha256.get_or_insert_with(|| sha256_bytes(block))
            } else {
                sha256_bytes(block)
            };
            if let Some(hit) = cands
                .iter()
                .find(|s| crate::core::simd::compare_blocks_simd(&s.strong, &strong).is_none())
            {
                matched_offset = Some(hit.offset);
            }
        }

        if let Some(dest_offset) = matched_offset {
            if pos > lit_start {
                ops.push(DeltaOp::Literal {
                    src_offset: lit_start as u64,
                    len: pos - lit_start,
                });
            }
            ops.push(DeltaOp::CopyDestBlock {
                dest_offset,
                len: bs,
            });
            pos += bs;
            lit_start = pos;
            rolling = None;
        } else {
            pos += 1;
        }
    }

    if lit_start < src_data.len() {
        ops.push(DeltaOp::Literal {
            src_offset: lit_start as u64,
            len: src_data.len() - lit_start,
        });
    }
    ops
}

/// Applies an rsync-style delta block copy from `src_path` onto `dest_path`.
/// If `dest_path` does not exist yet, performs a direct copy and reports 0 reused bytes.
pub fn apply_delta_copy(
    src_path: &Path,
    dest_path: &Path,
    block_size: usize,
) -> Result<DeltaStats, String> {
    let src_ext = to_extended_path(&src_path.to_string_lossy());
    let src_data = fs::read(&src_ext).map_err(|e| format!("read src {}: {e}", src_path.display()))?;
    let total = src_data.len() as u64;

    if !dest_path.exists() {
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let dst_ext = to_extended_path(&dest_path.to_string_lossy());
        fs::write(&dst_ext, &src_data).map_err(|e| format!("write dest: {e}"))?;
        return Ok(DeltaStats {
            total_bytes: total,
            reused_bytes: 0,
            literal_bytes: total,
            blocks_reused: 0,
        });
    }

    let sigs = compute_block_signatures(dest_path, block_size)?;
    let ops = compute_delta_plan(&src_data, &sigs, block_size);

    let dst_ext = to_extended_path(&dest_path.to_string_lossy());
    let mut old_dst = File::open(&dst_ext).map_err(|e| format!("open old dest: {e}"))?;

    let tmp_path = dest_path.with_extension(format!(
        "{}.sc_delta_tmp",
        dest_path.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    let tmp_ext = to_extended_path(&tmp_path.to_string_lossy());
    let mut out = File::create(&tmp_ext).map_err(|e| format!("create delta tmp: {e}"))?;

    let mut stats = DeltaStats {
        total_bytes: total,
        ..DeltaStats::default()
    };
    let mut block_buf = vec![0u8; block_size.max(64)];

    for op in ops {
        match op {
            DeltaOp::CopyDestBlock { dest_offset, len } => {
                if block_buf.len() < len {
                    block_buf.resize(len, 0);
                }
                old_dst
                    .seek(SeekFrom::Start(dest_offset))
                    .map_err(|e| format!("seek old dest: {e}"))?;
                old_dst
                    .read_exact(&mut block_buf[..len])
                    .map_err(|e| format!("read old dest block: {e}"))?;
                out.write_all(&block_buf[..len])
                    .map_err(|e| format!("write reused block: {e}"))?;
                stats.reused_bytes += len as u64;
                stats.blocks_reused += 1;
            }
            DeltaOp::Literal { src_offset, len } => {
                let start = src_offset as usize;
                out.write_all(&src_data[start..start + len])
                    .map_err(|e| format!("write literal bytes: {e}"))?;
                stats.literal_bytes += len as u64;
            }
        }
    }
    out.flush().map_err(|e| format!("flush delta tmp: {e}"))?;
    drop(out);
    drop(old_dst);

    // Replace destination atomically via MoveFileExW (never delete original before rename!).
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let mut src_w: Vec<u16> = tmp_ext.encode_utf16().collect();
        src_w.push(0);
        let mut dst_w: Vec<u16> = dst_ext.encode_utf16().collect();
        dst_w.push(0);
        unsafe {
            MoveFileExW(
                PCWSTR(src_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| {
            let _ = fs::remove_file(&tmp_ext);
            format!("commit delta file: {e}")
        })?;
    }
    Ok(stats)
}
