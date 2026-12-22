//! Cross-Network Clipboard Portal (`src/net_transfer/clipboard_portal.rs`) — Tier 2 Feature T2-2.
//!
//! Zero external crates, Windows 7 SP1+ compatible (`AddClipboardFormatListener`, `CF_UNICODETEXT`,
//! `CF_DIB`, and pure-Rust lossless PNG encoding/decoding over `crate::core::archive` Deflate/CRC32).
//!
//! Security & loop-prevention properties:
//! - Carried strictly inside the authenticated AES-256-GCM `v3` share-code session.
//! - Hard payload size bounds (`MAX_CLIPBOARD_TEXT_BYTES = 1 MiB`, `MAX_CLIPBOARD_PNG_BYTES = 3.5 MiB`)
//!   stay safely beneath `EncryptedFrameCodec::MAX_DATA_CHUNK_BYTES` (4 MiB).
//! - PNG decompression enforces strict dimension and pixel-buffer caps (anti-decompression-bomb).
//! - [`ClipboardEchoGuard`] tracks the SHA-256 digest of recently applied remote clipboard items
//!   so `WM_CLIPBOARDUPDATE` never bounces an incoming item back to the sender.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};

use crate::core::archive::{crc32, deflate_compress};
use crate::net_transfer::protocol::CngSha256;

/// Wire prefix for UTF-8 text clipboard frames inside an encrypted `v3` session.
pub const CLIPBOARD_TEXT_PREFIX: &[u8] = b"CLIP_TXT:";
/// Wire prefix for lossless PNG screenshot frames inside an encrypted `v3` session.
pub const CLIPBOARD_PNG_PREFIX: &[u8] = b"CLIP_PNG:";
/// Standard 8-byte PNG signature.
pub const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Maximum UTF-8 text payload accepted by the Clipboard Portal (1 MiB).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;
/// Maximum PNG payload accepted by the Clipboard Portal (3.5 MiB, fits in 4 MiB AES-GCM frame).
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 3_500_000;
/// Anti-bomb upper bound on decoded PNG width/height.
const MAX_IMAGE_DIMENSION: u32 = 8192;
/// Anti-bomb upper bound on decoded raw RGBA bytes (64 MiB).
const MAX_RAW_PIXEL_BYTES: usize = 64 * 1024 * 1024;

/// Clipboard payload transferred over a live `v3` E2EE session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    PngImage(Vec<u8>),
}

impl ClipboardPayload {
    pub fn is_image(&self) -> bool {
        matches!(self, Self::PngImage(_))
    }

    pub fn byte_len(&self) -> usize {
        match self {
            Self::Text(s) => s.len(),
            Self::PngImage(b) => b.len(),
        }
    }

    pub fn text_preview(&self, max_chars: usize) -> String {
        match self {
            Self::Text(s) => {
                let single: String = s
                    .chars()
                    .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                    .take(max_chars)
                    .collect();
                single.trim().to_string()
            }
            Self::PngImage(b) => format!("PNG ({} KB)", (b.len() + 1023) / 1024),
        }
    }

    /// Computes a deterministic SHA-256 digest of the payload for echo-loop suppression.
    pub fn digest(&self) -> [u8; 32] {
        let mut hasher = match CngSha256::new() {
            Ok(h) => h,
            Err(_) => return [0u8; 32],
        };
        match self {
            Self::Text(s) => {
                let _ = hasher.update(b"T");
                let _ = hasher.update(s.as_bytes());
            }
            Self::PngImage(b) => {
                let _ = hasher.update(b"P");
                let _ = hasher.update(b);
            }
        }
        hasher.finalize().unwrap_or([0u8; 32])
    }
}

/// Encodes a [`ClipboardPayload`] into a `CLIP_TXT:` or `CLIP_PNG:` frame body.
pub fn encode_clipboard_frame(payload: &ClipboardPayload) -> Result<Vec<u8>, String> {
    match payload {
        ClipboardPayload::Text(text) => {
            let bytes = text.as_bytes();
            if bytes.is_empty() {
                return Err("Clipboard text payload is empty".to_string());
            }
            if bytes.len() > MAX_CLIPBOARD_TEXT_BYTES {
                return Err(format!(
                    "Clipboard text exceeds {} byte limit",
                    MAX_CLIPBOARD_TEXT_BYTES
                ));
            }
            let mut out = Vec::with_capacity(CLIPBOARD_TEXT_PREFIX.len() + bytes.len());
            out.extend_from_slice(CLIPBOARD_TEXT_PREFIX);
            out.extend_from_slice(bytes);
            Ok(out)
        }
        ClipboardPayload::PngImage(png) => {
            if png.len() < PNG_SIGNATURE.len() || &png[..8] != PNG_SIGNATURE {
                return Err("Clipboard image payload is not a valid PNG".to_string());
            }
            if png.len() > MAX_CLIPBOARD_PNG_BYTES {
                return Err(format!(
                    "Clipboard PNG ({} bytes) exceeds {} byte limit",
                    png.len(),
                    MAX_CLIPBOARD_PNG_BYTES
                ));
            }
            let mut out = Vec::with_capacity(CLIPBOARD_PNG_PREFIX.len() + png.len());
            out.extend_from_slice(CLIPBOARD_PNG_PREFIX);
            out.extend_from_slice(png);
            Ok(out)
        }
    }
}

/// Decodes a `CLIP_TXT:` or `CLIP_PNG:` frame body; returns `Ok(None)` for unrelated control frames.
pub fn decode_clipboard_frame(body: &[u8]) -> Result<Option<ClipboardPayload>, String> {
    if let Some(rest) = body.strip_prefix(CLIPBOARD_TEXT_PREFIX) {
        if rest.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err("Incoming clipboard text exceeds safety limit".to_string());
        }
        let text = std::str::from_utf8(rest)
            .map_err(|_| "Incoming clipboard text is not valid UTF-8".to_string())?
            .to_string();
        return Ok(Some(ClipboardPayload::Text(text)));
    }
    if let Some(rest) = body.strip_prefix(CLIPBOARD_PNG_PREFIX) {
        if rest.len() > MAX_CLIPBOARD_PNG_BYTES {
            return Err("Incoming clipboard PNG exceeds safety limit".to_string());
        }
        if rest.len() < PNG_SIGNATURE.len() || &rest[..8] != PNG_SIGNATURE {
            return Err("Incoming clipboard PNG has invalid signature".to_string());
        }
        return Ok(Some(ClipboardPayload::PngImage(rest.to_vec())));
    }
    Ok(None)
}

/// Prevents `WM_CLIPBOARDUPDATE` from re-broadcasting a payload we just applied from the peer.
#[derive(Debug, Default)]
pub struct ClipboardEchoGuard {
    last_remote_digest: Option<([u8; 32], Instant)>,
    last_sent_digest: Option<([u8; 32], Instant)>,
}

impl ClipboardEchoGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call immediately BEFORE writing a remote payload to the local Windows clipboard.
    pub fn mark_remote_applied(&mut self, payload: &ClipboardPayload) {
        self.last_remote_digest = Some((payload.digest(), Instant::now()));
    }

    /// Returns `true` when `payload` should be broadcast to the peer (not a remote echo and not a
    /// rapid duplicate of the last outbound item).
    pub fn should_send_local(&mut self, payload: &ClipboardPayload) -> bool {
        let digest = payload.digest();
        let now = Instant::now();
        if let Some((remote_digest, at)) = self.last_remote_digest {
            if remote_digest == digest && now.duration_since(at) < Duration::from_secs(4) {
                return false;
            }
        }
        if let Some((sent_digest, at)) = self.last_sent_digest {
            if sent_digest == digest && now.duration_since(at) < Duration::from_millis(800) {
                return false;
            }
        }
        self.last_sent_digest = Some((digest, now));
        true
    }
}

/// Registers `hwnd` to receive `WM_CLIPBOARDUPDATE` (`0x031D`) notifications (Windows Vista/7+).
pub fn register_clipboard_listener(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { AddClipboardFormatListener(hwnd).is_ok() }
}

/// Unregisters `hwnd` from `WM_CLIPBOARDUPDATE` notifications.
pub fn unregister_clipboard_listener(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

/// Captures the current Windows clipboard as either `Text` (`CF_UNICODETEXT`) or lossless `PngImage`
/// (converted from `CF_DIB`).
pub fn capture_clipboard_payload(hwnd: HWND) -> Result<Option<ClipboardPayload>, String> {
    unsafe {
        let has_text = IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
        let has_dib = IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok();
        if !has_text && !has_dib {
            return Ok(None);
        }

        // Brief retry in case another app (e.g. Snipping Tool) momentarily holds the clipboard lock.
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(hwnd).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        if !opened {
            return Err("Could not open Windows clipboard".to_string());
        }

        let result = if has_text {
            read_open_clipboard_text().map(|opt| opt.map(ClipboardPayload::Text))
        } else {
            read_open_clipboard_dib().and_then(|opt| match opt {
                Some(dib) => dib_to_png(&dib).map(|png| Some(ClipboardPayload::PngImage(png))),
                None => Ok(None),
            })
        };

        let _ = CloseClipboard();
        result
    }
}

/// Applies a remote [`ClipboardPayload`] onto the local Windows clipboard so `Ctrl+V` pastes it.
pub fn apply_clipboard_payload(hwnd: HWND, payload: &ClipboardPayload) -> Result<(), String> {
    let (format_id, raw_bytes): (u32, Vec<u8>) = match payload {
        ClipboardPayload::Text(text) => {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            wide.push(0);
            let mut bytes = Vec::with_capacity(wide.len() * 2);
            for w in wide {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
            (CF_UNICODETEXT.0 as u32, bytes)
        }
        ClipboardPayload::PngImage(png) => {
            let dib = png_to_dib(png)?;
            (CF_DIB.0 as u32, dib)
        }
    };

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(hwnd).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        if !opened {
            return Err("Could not open Windows clipboard for writing".to_string());
        }

        let write_res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hmem = GlobalAlloc(GMEM_MOVEABLE, raw_bytes.len())
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                return Err("GlobalLock returned null".to_string());
            }
            std::ptr::copy_nonoverlapping(raw_bytes.as_ptr(), ptr, raw_bytes.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(format_id, HANDLE(hmem.0))
                .map_err(|e| format!("SetClipboardData failed: {e}"))?;
            Ok(())
        })();

        let _ = CloseClipboard();
        write_res
    }
}

unsafe fn read_open_clipboard_text() -> Result<Option<String>, String> {
    let Ok(handle) = GetClipboardData(CF_UNICODETEXT.0 as u32) else {
        return Ok(None);
    };
    let hglobal = HGLOBAL(handle.0);
    let size = GlobalSize(hglobal);
    if size < 2 {
        return Ok(None);
    }
    let ptr = GlobalLock(hglobal) as *const u16;
    if ptr.is_null() {
        return Ok(None);
    }
    let max_u16 = (size / 2).min(MAX_CLIPBOARD_TEXT_BYTES);
    let slice = std::slice::from_raw_parts(ptr, max_u16);
    let nul = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..nul]);
    let _ = GlobalUnlock(hglobal);
    if text.is_empty() {
        Ok(None)
    } else if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        Err("Clipboard text exceeds 1 MiB transfer cap".to_string())
    } else {
        Ok(Some(text))
    }
}

unsafe fn read_open_clipboard_dib() -> Result<Option<Vec<u8>>, String> {
    let Ok(handle) = GetClipboardData(CF_DIB.0 as u32) else {
        return Ok(None);
    };
    let hglobal = HGLOBAL(handle.0);
    let size = GlobalSize(hglobal);
    if size < 40 || size > MAX_RAW_PIXEL_BYTES + 4096 {
        return Ok(None);
    }
    let ptr = GlobalLock(hglobal) as *const u8;
    if ptr.is_null() {
        return Ok(None);
    }
    let data = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = GlobalUnlock(hglobal);
    Ok(Some(data))
}

// ---------------------------------------------------------------------------
// Pure-Rust Lossless CF_DIB <-> PNG Codec (Zero External Crates)
// ---------------------------------------------------------------------------

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let c = crc32(&out[crc_start..]);
    out.extend_from_slice(&c.to_be_bytes());
}

/// Converts a Windows `CF_DIB` buffer (24bpp or 32bpp `BI_RGB`/`BI_BITFIELDS`, bottom-up or
/// top-down) into a standard lossless PNG byte stream (RGBA8, PNG Sub filter + zlib/deflate).
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>, String> {
    if dib.len() < 40 {
        return Err("CF_DIB buffer shorter than BITMAPINFOHEADER (40 bytes)".to_string());
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().unwrap()) as usize;
    if header_size < 40 || header_size > dib.len() {
        return Err(format!("Invalid DIB header size: {header_size}"));
    }
    let width_i32 = i32::from_le_bytes(dib[4..8].try_into().unwrap());
    let height_i32 = i32::from_le_bytes(dib[8..12].try_into().unwrap());
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().unwrap());
    let compression = u32::from_le_bytes(dib[16..20].try_into().unwrap());
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().unwrap()) as usize;

    if width_i32 <= 0 || height_i32 == 0 {
        return Err("Invalid DIB dimensions".to_string());
    }
    let width = width_i32 as u32;
    let top_down = height_i32 < 0;
    let height = height_i32.unsigned_abs();
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!("DIB image too large ({width}x{height})"));
    }
    if bit_count != 24 && bit_count != 32 {
        return Err(format!("Unsupported DIB bit depth: {bit_count}bpp (need 24 or 32)"));
    }
    if compression != 0 && compression != 3 {
        return Err(format!("Unsupported DIB compression mode: {compression}"));
    }

    // BI_BITFIELDS (3) on a 40-byte BITMAPINFOHEADER appends 3 DWORD color masks immediately after.
    let masks_extra = if compression == 3 && header_size == 40 {
        12usize
    } else {
        0usize
    };
    let palette_bytes = clr_used.saturating_mul(4);
    let pixel_offset = header_size
        .saturating_add(masks_extra)
        .saturating_add(palette_bytes);
    if pixel_offset > dib.len() {
        return Err("DIB pixel offset exceeds buffer".to_string());
    }

    let bpp = (bit_count / 8) as usize;
    let src_stride = ((width as usize) * bpp + 3) & !3;
    let needed = src_stride
        .checked_mul(height as usize)
        .ok_or_else(|| "DIB byte size overflow".to_string())?;
    if pixel_offset + needed > dib.len() {
        return Err("DIB pixel buffer truncated".to_string());
    }
    let pixels = &dib[pixel_offset..pixel_offset + needed];

    // Check if 32bpp DIB has any non-zero alpha; GDI screenshots frequently set alpha=0 for all
    // pixels, so force opaque alpha=255 when every pixel has alpha==0.
    let force_opaque = if bpp == 4 {
        let mut any_nonzero_alpha = false;
        'scan: for y in 0..height as usize {
            let row = &pixels[y * src_stride..(y + 1) * src_stride];
            for x in 0..width as usize {
                if row[x * 4 + 3] != 0 {
                    any_nonzero_alpha = true;
                    break 'scan;
                }
            }
        }
        !any_nonzero_alpha
    } else {
        true
    };

    // Build PNG filtered scanlines (filter type 1 = Sub for strong screenshot compression).
    let row_rgba_bytes = (width as usize) * 4;
    let total_raw = (row_rgba_bytes + 1)
        .checked_mul(height as usize)
        .ok_or_else(|| "PNG scanline size overflow".to_string())?;
    if total_raw > MAX_RAW_PIXEL_BYTES {
        return Err("Image exceeds raw pixel safety bound".to_string());
    }

    let mut filtered = Vec::with_capacity(total_raw);
    let mut row_rgba = vec![0u8; row_rgba_bytes];

    for y in 0..height as usize {
        let src_y = if top_down { y } else { (height as usize - 1) - y };
        let src_row = &pixels[src_y * src_stride..(src_y + 1) * src_stride];
        for x in 0..width as usize {
            let si = x * bpp;
            let di = x * 4;
            row_rgba[di] = src_row[si + 2]; // R
            row_rgba[di + 1] = src_row[si + 1]; // G
            row_rgba[di + 2] = src_row[si]; // B
            row_rgba[di + 3] = if force_opaque { 255 } else { src_row[si + 3] }; // A
        }
        filtered.push(1u8); // Filter type 1: Sub (bpp = 4)
        for i in 0..row_rgba_bytes {
            let left = if i >= 4 { row_rgba[i - 4] } else { 0 };
            filtered.push(row_rgba[i].wrapping_sub(left));
        }
    }

    // Wrap raw RFC 1951 deflate in zlib container (CMF=0x78, FLG=0x01 + deflate + Adler-32 BE).
    let deflated = deflate_compress(&filtered);
    let mut zlib = Vec::with_capacity(2 + deflated.len() + 4);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.extend_from_slice(&deflated);
    zlib.extend_from_slice(&adler32(&filtered).to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type 6 = RGBA
    ihdr[10] = 0; // deflate
    ihdr[11] = 0; // standard filter set
    ihdr[12] = 0; // no interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);

    if png.len() > MAX_CLIPBOARD_PNG_BYTES {
        return Err(format!(
            "Encoded screenshot PNG ({} bytes) exceeds {} byte portal limit",
            png.len(),
            MAX_CLIPBOARD_PNG_BYTES
        ));
    }
    Ok(png)
}

/// Decodes a lossless PNG byte stream (color type 2 RGB or 6 RGBA, 8-bit, non-interlaced) into a
/// Windows 32bpp bottom-up `CF_DIB` buffer ready for `SetClipboardData(CF_DIB, ...)`.
pub fn png_to_dib(png: &[u8]) -> Result<Vec<u8>, String> {
    if png.len() < PNG_SIGNATURE.len() || &png[..8] != PNG_SIGNATURE {
        return Err("Invalid PNG signature".to_string());
    }
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut idat = Vec::new();
    let mut saw_ihdr = false;

    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let ctype: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        if data_end + 4 > png.len() {
            return Err("Truncated PNG chunk".to_string());
        }
        let expected_crc = u32::from_be_bytes(png[data_end..data_end + 4].try_into().unwrap());
        let actual_crc = crc32(&png[pos + 4..data_end]);
        if expected_crc != actual_crc {
            return Err("PNG chunk CRC-32 mismatch".to_string());
        }
        let chunk_data = &png[data_start..data_end];
        match &ctype {
            b"IHDR" => {
                if chunk_data.len() != 13 {
                    return Err("Invalid PNG IHDR length".to_string());
                }
                width = u32::from_be_bytes(chunk_data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(chunk_data[4..8].try_into().unwrap());
                let bit_depth = chunk_data[8];
                color_type = chunk_data[9];
                let interlace = chunk_data[12];
                if width == 0
                    || height == 0
                    || width > MAX_IMAGE_DIMENSION
                    || height > MAX_IMAGE_DIMENSION
                {
                    return Err(format!("Unsupported PNG dimensions: {width}x{height}"));
                }
                if bit_depth != 8 || (color_type != 2 && color_type != 6) || interlace != 0 {
                    return Err(format!(
                        "Unsupported PNG format (depth={bit_depth}, color={color_type}, interlace={interlace})"
                    ));
                }
                saw_ihdr = true;
            }
            b"IDAT" => {
                if idat.len() + chunk_data.len() > MAX_CLIPBOARD_PNG_BYTES {
                    return Err("PNG IDAT exceeds clipboard size cap".to_string());
                }
                idat.extend_from_slice(chunk_data);
            }
            b"IEND" => break,
            _ => {}
        }
        pos = data_end + 4;
    }

    if !saw_ihdr || idat.len() < 6 {
        return Err("PNG missing IHDR or IDAT".to_string());
    }
    let zlib_header_ok = (idat[0] & 0x0F) == 8
        && (((idat[0] as u16) * 256 + idat[1] as u16) % 31 == 0)
        && (idat[1] & 0x20) == 0;
    if !zlib_header_ok {
        return Err("Unsupported zlib header in PNG IDAT".to_string());
    }
    let bpp: usize = if color_type == 6 { 4 } else { 3 };
    let stride = (width as usize) * bpp;
    let expected_raw_len = (stride + 1)
        .checked_mul(height as usize)
        .ok_or_else(|| "PNG raw length overflow".to_string())?;
    if expected_raw_len > MAX_RAW_PIXEL_BYTES {
        return Err("PNG decompressed scanline length exceeds safety cap".to_string());
    }
    let deflated = &idat[2..idat.len() - 4];
    let expected_adler = u32::from_be_bytes(idat[idat.len() - 4..].try_into().unwrap());
    let raw_scanlines =
        crate::core::archive::deflate_decompress_bounded(deflated, expected_raw_len)?;
    if adler32(&raw_scanlines) != expected_adler {
        return Err("PNG zlib Adler-32 mismatch".to_string());
    }
    if raw_scanlines.len() != expected_raw_len {
        return Err("PNG decompressed scanline length mismatch".to_string());
    }

    // Reconstruct unfiltered rows (supports all 5 PNG filter types: 0..=4).
    let mut prev_row = vec![0u8; stride];
    let mut curr_row = vec![0u8; stride];
    let dib_pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "DIB output size overflow".to_string())?;
    let mut dib = vec![0u8; 40 + dib_pixel_bytes];

    // Write 40-byte BITMAPINFOHEADER (32bpp bottom-up BI_RGB).
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    dib[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
    dib[14..16].copy_from_slice(&32u16.to_le_bytes()); // 32bpp BGRA
    dib[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib[20..24].copy_from_slice(&(dib_pixel_bytes as u32).to_le_bytes());

    let dib_stride = (width as usize) * 4;
    for y in 0..height as usize {
        let row_in = &raw_scanlines[y * (stride + 1)..(y + 1) * (stride + 1)];
        let filter = row_in[0];
        let payload = &row_in[1..];
        for i in 0..stride {
            let a = if i >= bpp { curr_row[i - bpp] } else { 0 };
            let b = prev_row[i];
            let c = if i >= bpp { prev_row[i - bpp] } else { 0 };
            curr_row[i] = match filter {
                0 => payload[i],
                1 => payload[i].wrapping_add(a),
                2 => payload[i].wrapping_add(b),
                3 => payload[i].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => payload[i].wrapping_add(paeth_predictor(a, b, c)),
                other => return Err(format!("Invalid PNG scanline filter: {other}")),
            };
        }

        let dst_y = (height as usize - 1) - y;
        let dst_row = &mut dib[40 + dst_y * dib_stride..40 + (dst_y + 1) * dib_stride];
        for x in 0..width as usize {
            let si = x * bpp;
            let di = x * 4;
            dst_row[di] = curr_row[si + 2]; // B
            dst_row[di + 1] = curr_row[si + 1]; // G
            dst_row[di + 2] = curr_row[si]; // R
            dst_row[di + 3] = if bpp == 4 { curr_row[si + 3] } else { 255 }; // A
        }
        prev_row.copy_from_slice(&curr_row);
    }

    Ok(dib)
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_dib_32(width: u32, height: i32) -> Vec<u8> {
        let abs_h = height.unsigned_abs() as usize;
        let w = width as usize;
        let mut dib = vec![0u8; 40 + w * abs_h * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        dib[8..12].copy_from_slice(&height.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&0u32.to_le_bytes());
        dib[20..24].copy_from_slice(&((w * abs_h * 4) as u32).to_le_bytes());

        for y in 0..abs_h {
            for x in 0..w {
                let idx = 40 + (y * w + x) * 4;
                dib[idx] = ((x * 17 + y * 5) & 0xFF) as u8; // B
                dib[idx + 1] = ((x * 7 + y * 13) & 0xFF) as u8; // G
                dib[idx + 2] = ((x * 3 + y * 29) & 0xFF) as u8; // R
                dib[idx + 3] = 255; // A
            }
        }
        dib
    }

    #[test]
    fn dib_to_png_and_back_is_lossless() {
        let orig_dib = make_test_dib_32(16, 12);
        let png = dib_to_png(&orig_dib).expect("encode PNG");
        assert_eq!(&png[..8], PNG_SIGNATURE);

        let restored = png_to_dib(&png).expect("decode PNG back to DIB");
        assert_eq!(restored.len(), orig_dib.len());
        assert_eq!(&restored[40..], &orig_dib[40..]);
    }

    #[test]
    fn clipboard_frame_roundtrip_and_echo_guard_prevent_loops() {
        let text = ClipboardPayload::Text("https://example.com/supercopy 🚀".to_string());
        let wire = encode_clipboard_frame(&text).expect("encode text");
        let decoded = decode_clipboard_frame(&wire).expect("decode text").unwrap();
        assert_eq!(decoded, text);

        // Non-clipboard frames return Ok(None).
        assert!(decode_clipboard_frame(b"WAIT").unwrap().is_none());

        // Invalid PNG signature rejected.
        assert!(encode_clipboard_frame(&ClipboardPayload::PngImage(vec![1, 2, 3])).is_err());

        // Echo guard suppresses immediately re-sending a remote-applied payload.
        let mut guard = ClipboardEchoGuard::new();
        guard.mark_remote_applied(&text);
        assert!(!guard.should_send_local(&text));

        let other = ClipboardPayload::Text("fresh local copy".to_string());
        assert!(guard.should_send_local(&other));
        // Rapid duplicate suppressed.
        assert!(!guard.should_send_local(&other));
    }
}
