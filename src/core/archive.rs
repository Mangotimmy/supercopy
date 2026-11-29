//! On-the-fly ZIP archive compression & extraction (Feature #10).
//!
//! Pure Rust, zero external crates. Supports both Store (method 0) and Deflate (method 8,
//! RFC 1951 fixed-Huffman + LZ77 sliding window) with UTF-8 filenames (GPB bit 11) and CRC-32
//! verification.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::core::path_utils::to_extended_path;

/// Compression method for ZIP entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipCompression {
    /// Store uncompressed (method 0). Fastest for already-compressed files.
    Stored,
    /// RFC 1951 Deflate (method 8). Falls back to Stored if compressed output is not smaller.
    Deflate,
}

/// Summary returned by [`compress_directory_to_zip`].
#[derive(Debug, Clone, Default)]
pub struct ZipWriteSummary {
    pub files_archived: u64,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
}

/// One entry header parsed from a ZIP archive.
#[derive(Debug, Clone)]
pub struct ZipEntryInfo {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
}

/// Computes IEEE 802.3 CRC-32.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Minimal RFC 1951 Deflate encoder/decoder (fixed Huffman + LZ77)
// ---------------------------------------------------------------------------

struct BitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_cnt: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u32) {
        self.bit_buf |= (value as u64) << self.bit_cnt;
        self.bit_cnt += count;
        while self.bit_cnt >= 8 {
            self.out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
        }
    }

    fn write_bits_msb(&mut self, value: u32, count: u32) {
        let mut rev = 0u32;
        for i in 0..count {
            if (value & (1 << (count - 1 - i))) != 0 {
                rev |= 1 << i;
            }
        }
        self.write_bits(rev, count);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_cnt > 0 {
            self.out.push((self.bit_buf & 0xFF) as u8);
        }
        self.out
    }
}

fn write_fixed_litlen(bw: &mut BitWriter, sym: u32) {
    if sym <= 143 {
        bw.write_bits_msb(0b0011_0000 + sym, 8);
    } else if sym <= 255 {
        bw.write_bits_msb(0b1_1001_0000 + (sym - 144), 9);
    } else if sym <= 279 {
        bw.write_bits_msb(sym - 256, 7);
    } else {
        bw.write_bits_msb(0b1100_0000 + (sym - 280), 8);
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn encode_length(len: usize) -> (u32, u32, u32) {
    for i in (0..LEN_BASE.len()).rev() {
        if len >= LEN_BASE[i] as usize {
            return (257 + i as u32, (len - LEN_BASE[i] as usize) as u32, LEN_EXTRA[i] as u32);
        }
    }
    (257, 0, 0)
}

fn encode_distance(dist: usize) -> (u32, u32, u32) {
    for i in (0..DIST_BASE.len()).rev() {
        if dist >= DIST_BASE[i] as usize {
            return (i as u32, (dist - DIST_BASE[i] as usize) as u32, DIST_EXTRA[i] as u32);
        }
    }
    (0, 0, 0)
}

/// Compresses `input` into a raw RFC 1951 Deflate stream using fixed Huffman codes + LZ77.
pub fn deflate_compress(input: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    // BFINAL=1, BTYPE=01 (fixed Huffman)
    bw.write_bits(1, 1);
    bw.write_bits(1, 2);

    let mut head = vec![usize::MAX; 4096];
    let mut pos = 0usize;
    let n = input.len();
    while pos < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if pos + 3 <= n {
            let h = (((input[pos] as usize) << 4)
                ^ ((input[pos + 1] as usize) << 2)
                ^ (input[pos + 2] as usize))
                & 0xFFF;
            let cand = head[h];
            head[h] = pos;
            if cand != usize::MAX && pos > cand && (pos - cand) <= 32768 {
                let max_l = (n - pos).min(258);
                let mut l = 0usize;
                while l < max_l && input[cand + l] == input[pos + l] {
                    l += 1;
                }
                if l >= 3 {
                    best_len = l;
                    best_dist = pos - cand;
                }
            }
        }
        if best_len >= 3 {
            let (lsym, lextra, lbits) = encode_length(best_len);
            write_fixed_litlen(&mut bw, lsym);
            if lbits > 0 {
                bw.write_bits(lextra, lbits);
            }
            let (dsym, dextra, dbits) = encode_distance(best_dist);
            bw.write_bits_msb(dsym, 5);
            if dbits > 0 {
                bw.write_bits(dextra, dbits);
            }
            pos += best_len;
        } else {
            write_fixed_litlen(&mut bw, input[pos] as u32);
            pos += 1;
        }
    }
    write_fixed_litlen(&mut bw, 256); // End of block
    bw.finish()
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, count: u32) -> Result<(), String> {
        while self.bit_cnt < count {
            if self.byte_pos >= self.data.len() {
                return Err("unexpected EOF in deflate stream".to_string());
            }
            self.bit_buf |= (self.data[self.byte_pos] as u64) << self.bit_cnt;
            self.byte_pos += 1;
            self.bit_cnt += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure(count)?;
        let val = (self.bit_buf & ((1u64 << count) - 1)) as u32;
        self.bit_buf >>= count;
        self.bit_cnt -= count;
        Ok(val)
    }

    fn read_bit(&mut self) -> Result<u32, String> {
        self.read_bits(1)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt % 8;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }
}

fn read_fixed_litlen(br: &mut BitReader<'_>) -> Result<u32, String> {
    let mut code = 0u32;
    for bits in 1..=9 {
        code = (code << 1) | br.read_bit()?;
        if bits == 7 && code <= 0b001_0111 {
            return Ok(256 + code);
        }
        if bits == 8 {
            if (0b0011_0000..=0b1011_1111).contains(&code) {
                return Ok(code - 0b0011_0000);
            }
            if (0b1100_0000..=0b1100_0111).contains(&code) {
                return Ok(280 + (code - 0b1100_0000));
            }
        }
        if bits == 9 && (0b1_1001_0000..=0b1_1111_1111).contains(&code) {
            return Ok(144 + (code - 0b1_1001_0000));
        }
    }
    Err("invalid fixed Huffman code in deflate stream".to_string())
}

/// Decompresses a raw RFC 1951 Deflate stream (stored or fixed-Huffman blocks).
pub fn deflate_decompress(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut br = BitReader::new(input);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_bits(16)? as usize;
                let nlen = br.read_bits(16)? as usize;
                if (len ^ 0xFFFF) != nlen {
                    return Err("corrupt stored deflate block length".to_string());
                }
                for _ in 0..len {
                    out.push(br.read_bits(8)? as u8);
                }
            }
            1 => loop {
                let sym = read_fixed_litlen(&mut br)?;
                if sym < 256 {
                    out.push(sym as u8);
                } else if sym == 256 {
                    break;
                } else if sym <= 285 {
                    let li = (sym - 257) as usize;
                    let len = LEN_BASE[li] as usize + br.read_bits(LEN_EXTRA[li] as u32)? as usize;
                    let mut dcode = 0u32;
                    for _ in 0..5 {
                        dcode = (dcode << 1) | br.read_bit()?;
                    }
                    if dcode as usize >= DIST_BASE.len() {
                        return Err("invalid distance code in deflate stream".to_string());
                    }
                    let dist = DIST_BASE[dcode as usize] as usize
                        + br.read_bits(DIST_EXTRA[dcode as usize] as u32)? as usize;
                    if dist == 0 || dist > out.len() {
                        return Err("invalid back-reference distance in deflate stream".to_string());
                    }
                    for _ in 0..len {
                        let b = out[out.len() - dist];
                        out.push(b);
                    }
                } else {
                    return Err("invalid literal/length symbol in deflate stream".to_string());
                }
            },
            _ => {
                return Err(format!("unsupported deflate block type {btype}"));
            }
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// ZIP Writer & Reader
// ---------------------------------------------------------------------------

struct CentralRecord {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

/// Streaming ZIP archive writer.
pub struct ZipArchiveWriter {
    file: File,
    offset: u64,
    records: Vec<CentralRecord>,
    summary: ZipWriteSummary,
}

impl ZipArchiveWriter {
    /// Creates a new ZIP file at `path`.
    pub fn create(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let ext = to_extended_path(&path.to_string_lossy());
        let file = File::create(&ext).map_err(|e| format!("create zip {}: {e}", path.display()))?;
        Ok(Self {
            file,
            offset: 0,
            records: Vec::new(),
            summary: ZipWriteSummary::default(),
        })
    }

    /// Writes one entry into the archive.
    pub fn add_bytes(
        &mut self,
        archive_name: &str,
        data: &[u8],
        compression: ZipCompression,
    ) -> Result<(), String> {
        let norm_name = archive_name.replace('\\', "/");
        let name_bytes = norm_name.as_bytes().to_vec();
        let crc = crc32(data);
        let (method, payload): (u16, Vec<u8>) = match compression {
            ZipCompression::Stored => (0, data.to_vec()),
            ZipCompression::Deflate => {
                let deflated = deflate_compress(data);
                if deflated.len() < data.len() {
                    (8, deflated)
                } else {
                    (0, data.to_vec())
                }
            }
        };

        let local_offset = u32::try_from(self.offset)
            .map_err(|_| "ZIP offset exceeds 4 GiB standard ZIP limit".to_string())?;
        let comp_size = u32::try_from(payload.len())
            .map_err(|_| "ZIP entry exceeds 4 GiB standard ZIP limit".to_string())?;
        let uncomp_size = u32::try_from(data.len())
            .map_err(|_| "ZIP entry exceeds 4 GiB standard ZIP limit".to_string())?;

        let mut hdr = Vec::with_capacity(30 + name_bytes.len());
        hdr.extend_from_slice(&0x0403_4B50u32.to_le_bytes()); // Local file header signature
        hdr.extend_from_slice(&20u16.to_le_bytes()); // Version needed: 2.0
        hdr.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        hdr.extend_from_slice(&method.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // mod time
        hdr.extend_from_slice(&0u16.to_le_bytes()); // mod date
        hdr.extend_from_slice(&crc.to_le_bytes());
        hdr.extend_from_slice(&comp_size.to_le_bytes());
        hdr.extend_from_slice(&uncomp_size.to_le_bytes());
        hdr.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // extra len
        hdr.extend_from_slice(&name_bytes);

        self.file
            .write_all(&hdr)
            .map_err(|e| format!("write zip header: {e}"))?;
        self.file
            .write_all(&payload)
            .map_err(|e| format!("write zip payload: {e}"))?;

        self.offset += (hdr.len() + payload.len()) as u64;
        self.summary.files_archived += 1;
        self.summary.uncompressed_bytes += data.len() as u64;
        self.summary.compressed_bytes += payload.len() as u64;
        self.records.push(CentralRecord {
            name: name_bytes,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_offset,
        });
        Ok(())
    }

    /// Finalizes the central directory and EOCD record, returning the write summary.
    pub fn finish(mut self) -> Result<ZipWriteSummary, String> {
        let cd_offset = u32::try_from(self.offset)
            .map_err(|_| "ZIP central directory offset exceeds 4 GiB".to_string())?;
        let mut cd_size = 0u32;
        for rec in &self.records {
            let mut cd = Vec::with_capacity(46 + rec.name.len());
            cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes()); // Central directory signature
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
            cd.extend_from_slice(&rec.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&rec.crc.to_le_bytes());
            cd.extend_from_slice(&rec.comp_size.to_le_bytes());
            cd.extend_from_slice(&rec.uncomp_size.to_le_bytes());
            cd.extend_from_slice(&(rec.name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            cd.extend_from_slice(&rec.local_offset.to_le_bytes());
            cd.extend_from_slice(&rec.name);
            self.file
                .write_all(&cd)
                .map_err(|e| format!("write zip central dir: {e}"))?;
            cd_size = cd_size.saturating_add(cd.len() as u32);
        }

        let count = self.records.len().min(u16::MAX as usize) as u16;
        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&count.to_le_bytes());
        eocd.extend_from_slice(&count.to_le_bytes());
        eocd.extend_from_slice(&cd_size.to_le_bytes());
        eocd.extend_from_slice(&cd_offset.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        self.file
            .write_all(&eocd)
            .map_err(|e| format!("write zip EOCD: {e}"))?;
        self.file
            .flush()
            .map_err(|e| format!("flush zip: {e}"))?;
        Ok(self.summary)
    }
}

/// Recursively compresses `source_dir` into a ZIP archive at `zip_path`.
pub fn compress_directory_to_zip(
    source_dir: &Path,
    zip_path: &Path,
    compression: ZipCompression,
) -> Result<ZipWriteSummary, String> {
    let mut writer = ZipArchiveWriter::create(zip_path)?;
    add_dir_recursive(&mut writer, source_dir, source_dir, compression)?;
    writer.finish()
}

fn add_dir_recursive(
    writer: &mut ZipArchiveWriter,
    root: &Path,
    cur: &Path,
    compression: ZipCompression,
) -> Result<(), String> {
    let ext = to_extended_path(&cur.to_string_lossy());
    let rd = fs::read_dir(&ext).map_err(|e| format!("read_dir {}: {e}", cur.display()))?;
    for entry in rd.flatten() {
        let path = cur.join(entry.file_name());
        let meta = entry
            .metadata()
            .map_err(|e| format!("metadata {}: {e}", path.display()))?;
        if meta.is_dir() {
            if !meta.file_type().is_symlink() {
                add_dir_recursive(writer, root, &path, compression)?;
            }
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let file_ext = to_extended_path(&path.to_string_lossy());
            let mut f = File::open(&file_ext).map_err(|e| format!("open {}: {e}", path.display()))?;
            let mut data = Vec::new();
            f.read_to_end(&mut data)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            writer.add_bytes(&rel, &data, compression)?;
        }
    }
    Ok(())
}

/// Extracts all entries from `zip_path` into `dest_dir`, verifying CRC-32 and rejecting path traversal.
pub fn extract_zip_to_directory(zip_path: &Path, dest_dir: &Path) -> Result<Vec<ZipEntryInfo>, String> {
    let ext = to_extended_path(&zip_path.to_string_lossy());
    let bytes = fs::read(&ext).map_err(|e| format!("read zip {}: {e}", zip_path.display()))?;
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("create dest {}: {e}", dest_dir.display()))?;

    let mut pos = 0usize;
    let mut extracted = Vec::new();
    while pos + 30 <= bytes.len() {
        let sig = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        if sig != 0x0403_4B50 {
            break;
        }
        let method = u16::from_le_bytes([bytes[pos + 8], bytes[pos + 9]]);
        let expected_crc =
            u32::from_le_bytes([bytes[pos + 14], bytes[pos + 15], bytes[pos + 16], bytes[pos + 17]]);
        let comp_size =
            u32::from_le_bytes([bytes[pos + 18], bytes[pos + 19], bytes[pos + 20], bytes[pos + 21]]);
        let uncomp_size =
            u32::from_le_bytes([bytes[pos + 22], bytes[pos + 23], bytes[pos + 24], bytes[pos + 25]]);
        let name_len = u16::from_le_bytes([bytes[pos + 26], bytes[pos + 27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
        let data_start = pos + 30 + name_len + extra_len;
        let data_end = data_start.saturating_add(comp_size as usize);
        if data_end > bytes.len() {
            return Err("truncated ZIP local entry".to_string());
        }
        let name = String::from_utf8_lossy(&bytes[pos + 30..pos + 30 + name_len]).into_owned();
        // Reject Zip Slip traversal paths, Windows drive-letter prefixes, and NTFS ADS colons.
        if name.starts_with('/')
            || name.starts_with('\\')
            || name.contains(':')
            || name.bytes().any(|b| b < 0x20)
            || name.split(['/', '\\']).any(|s| s == "..")
        {
            return Err(format!("unsafe path traversal in ZIP entry: {name}"));
        }
        let payload = &bytes[data_start..data_end];
        let plain = match method {
            0 => payload.to_vec(),
            8 => deflate_decompress(payload)?,
            other => return Err(format!("unsupported ZIP compression method {other}")),
        };
        if crc32(&plain) != expected_crc {
            return Err(format!("CRC-32 mismatch for ZIP entry {name}"));
        }
        if !name.ends_with('/') {
            let out_path: PathBuf = dest_dir.join(name.replace('/', "\\"));
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
            }
            let out_ext = to_extended_path(&out_path.to_string_lossy());
            fs::write(&out_ext, &plain)
                .map_err(|e| format!("write extracted {}: {e}", out_path.display()))?;
        }
        extracted.push(ZipEntryInfo {
            name,
            method,
            crc32: expected_crc,
            compressed_size: comp_size,
            uncompressed_size: uncomp_size,
        });
        pos = data_end;
    }
    Ok(extracted)
}
