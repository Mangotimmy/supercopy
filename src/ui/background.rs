//! Optional custom window background image (Appearance setting).
//!
//! Decoding uses WIC (the same COM factory pattern as `shell_icons`), which handles the common
//! PNG/JPEG/BMP/GIF formats on Windows 7 SP1 through Windows 11. The renderer draws the bitmap
//! behind the glass surfaces; a themed scrim keeps text readable.

use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::Graphics::Imaging::IWICFormatConverter;

/// Aspect-fill ("cover") destination rectangle inside a target box, centered.
///
/// Pure so the layout is unit-testable without a GPU or a real image.
pub fn cover_rect(image_w: f32, image_h: f32, target_w: f32, target_h: f32) -> (f32, f32, f32, f32) {
    if !image_w.is_finite()
        || !image_h.is_finite()
        || !target_w.is_finite()
        || !target_h.is_finite()
        || image_w <= 0.0
        || image_h <= 0.0
        || target_w <= 0.0
        || target_h <= 0.0
    {
        return (0.0, 0.0, target_w.max(0.0), target_h.max(0.0));
    }
    let scale = (target_w / image_w).max(target_h / image_h);
    let w = image_w * scale;
    let h = image_h * scale;
    ((target_w - w) * 0.5, (target_h - h) * 0.5, w, h)
}

pub const PRESET_SUPERCOPY_GIRL: &str = "preset:supercopy_girl";
pub const PRESET_SUPERCOPY_GIRL_CYBER: &str = "preset:supercopy_girl_cyber";
pub const PRESET_SUPERCOPY_GIRL_LIVE: &str = "preset:supercopy_girl_live";

const SUPERCOPY_GIRL_BYTES: &[u8] = include_bytes!("../../assets/supercopy_girl_bg.jpg");
const SUPERCOPY_GIRL_CYBER_BYTES: &[u8] = include_bytes!("../../assets/supercopy_girl_cyber.jpg");

/// Resolves built-in static wallpaper preset identifiers (`supercopy_girl`, `supercopy_girl_cyber`)
/// to cached local files. Live2D-style animated puppets decode directly from memory in `ui::puppet`.
pub fn resolve_preset_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let (filename, bytes): (&str, &[u8]) = if trimmed.eq_ignore_ascii_case(PRESET_SUPERCOPY_GIRL) {
        ("supercopy_girl_bg.jpg", SUPERCOPY_GIRL_BYTES)
    } else if trimmed.eq_ignore_ascii_case(PRESET_SUPERCOPY_GIRL_CYBER) {
        ("supercopy_girl_cyber.jpg", SUPERCOPY_GIRL_CYBER_BYTES)
    } else {
        return None;
    };
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SuperCopy")
        .join("cache");
    let dest = base.join(filename);
    let need_write = std::fs::metadata(&dest)
        .map(|m| m.len() != bytes.len() as u64)
        .unwrap_or(true);
    if need_write {
        let _ = std::fs::create_dir_all(&base);
        let _ = std::fs::write(&dest, bytes);
    }
    Some(dest)
}

/// Returns true if `path` is an HTTP or HTTPS URL.
pub fn is_http_url(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.len() >= 8
        && (trimmed[..7].eq_ignore_ascii_case("http://")
            || trimmed[..8].eq_ignore_ascii_case("https://"))
}

/// Deterministic local cache path under `%LOCALAPPDATA%\SuperCopy\cache\` for a background URL.
pub fn cached_path_for_url(url: &str) -> PathBuf {
    // 64-bit FNV-1a hash of the URL so the filename is safe and collision-free.
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in url.trim().as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let clean_path = url.trim().split(['?', '#']).next().unwrap_or("");
    let ext = Path::new(clean_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp"))
        .unwrap_or_else(|| "img".to_string());
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SuperCopy")
        .join("cache");
    base.join(format!("bg_{:016x}.{}", hash, ext))
}

/// Downloads an HTTP/HTTPS background image into the local cache (max 20 MiB) and returns its path.
/// If a valid non-empty cached copy already exists, returns it immediately without network I/O.
pub fn download_background_url_to_cache(url: &str) -> Result<PathBuf, String> {
    const MAX_BG_BYTES: u64 = 20 * 1024 * 1024;
    let trimmed = url.trim();
    if !is_http_url(trimmed) {
        return Err("Not an HTTP/HTTPS URL".to_string());
    }
    let dest = cached_path_for_url(trimmed);
    if let Ok(meta) = std::fs::metadata(&dest) {
        if meta.len() > 0 && meta.len() <= MAX_BG_BYTES {
            return Ok(dest);
        }
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension("part");
    let tmp_str = tmp.to_string_lossy().to_string();
    crate::platform::updater::Updater::download_file(trimmed, &tmp_str, None)?;
    let meta = std::fs::metadata(&tmp)
        .map_err(|e| format!("Downloaded background image missing: {e}"))?;
    if meta.len() == 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err("Downloaded background image is empty".to_string());
    }
    if meta.len() > MAX_BG_BYTES {
        let _ = std::fs::remove_file(&tmp);
        return Err("Background image exceeds 20 MiB limit".to_string());
    }
    let _ = std::fs::remove_file(&dest);
    std::fs::rename(&tmp, &dest)
        .map_err(|e| format!("Failed to cache background image: {e}"))?;
    Ok(dest)
}

/// Decodes `path` into a premultiplied BGRA Direct2D bitmap owned by the render target.
///
/// Returns a readable error so the UI can show an inline message instead of a silent black window.
pub fn load_bitmap(target: &ID2D1RenderTarget, path: &str) -> Result<ID2D1Bitmap, String> {
    if path.trim().is_empty() {
        return Err("Empty background image path".to_string());
    }
    // SAFETY: COM is initialized by the UI thread; the factory and decoder are released with the
    // locals below. All pointers are valid for the duration of the calls.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("Cannot open background image: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("Cannot read background image frame: {e}"))?;
        let converter: IWICFormatConverter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC converter unavailable: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("Unsupported background image format: {e}"))?;
        target
            .CreateBitmapFromWicBitmap(&converter, None)
            .map_err(|e| format!("Cannot create background bitmap: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::cover_rect;

    #[test]
    fn cover_rect_fills_and_centers_for_any_aspect_ratio() {
        // Wide image into a square card: crop the sides, keep height.
        let (x, y, w, h) = cover_rect(400.0, 100.0, 100.0, 100.0);
        assert_eq!((x, y, w, h), (-150.0, 0.0, 400.0, 100.0));
        // Tall image: crop top/bottom.
        let (x, y, w, h) = cover_rect(100.0, 400.0, 100.0, 100.0);
        assert_eq!((x, y, w, h), (0.0, -150.0, 100.0, 400.0));
        // Degenerate inputs never divide by zero.
        assert_eq!(cover_rect(0.0, 10.0, 80.0, 40.0), (0.0, 0.0, 80.0, 40.0));
    }

    #[test]
    fn glass_strength_maps_to_the_requested_ranges_and_clamps() {
        let light = super::glass_params(0.0);
        assert!((light.sigma - 8.0).abs() < 0.01);
        assert!((light.tint_alpha - 0.20).abs() < 0.001);
        assert!((light.rim_alpha - 0.18).abs() < 0.001);
        assert!((light.saturation - 1.2).abs() < 0.001);
        let strong = super::glass_params(1.0);
        assert!((strong.sigma - 35.0).abs() < 0.01);
        assert!((strong.tint_alpha - 0.65).abs() < 0.001);
        assert!((strong.rim_alpha - 0.50).abs() < 0.001);
        assert!((strong.saturation - 1.8).abs() < 0.001);
        // Out-of-range / NaN inputs are clamped instead of producing a huge blur radius.
        assert_eq!(super::glass_params(9.0).sigma, 35.0);
        assert_eq!(super::glass_params(-3.0).sigma, 8.0);
        assert_eq!(super::glass_params(f32::NAN).sigma, 8.0);
    }

    #[test]
    fn box_blur_reduces_the_variance_of_a_checkerboard() {
        let (w, h) = (32usize, 32usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let v = if (x / 2 + y / 2) % 2 == 0 { 0 } else { 255 };
                px[i] = v;
                px[i + 1] = v;
                px[i + 2] = v;
                px[i + 3] = 255;
            }
        }
        let variance = |data: &[u8]| {
            let mean = data.iter().step_by(4).map(|v| *v as f64).sum::<f64>() / (w * h) as f64;
            data.iter()
                .step_by(4)
                .map(|v| {
                    let d = *v as f64 - mean;
                    d * d
                })
                .sum::<f64>()
                / (w * h) as f64
        };
        let before = variance(&px);
        super::blur_and_saturate(&mut px, w, h, 8.0, 1.2);
        let after = variance(&px);
        assert!(after < before * 0.5, "blur must smooth the checkerboard");
    }
}

/// Tunable Liquid Glass parameters derived from the 0..1 strength setting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassParams {
    /// Gaussian standard deviation in DIPs (8..35 per the Apple-glass spec).
    pub sigma: f32,
    /// Dark tint alpha (0.20 at lightest .. 0.65 at strongest).
    pub tint_alpha: f32,
    /// Rim-light peak alpha at the top-left stop (0.18 .. 0.50).
    pub rim_alpha: f32,
    /// Saturation multiplier (1.2 .. 1.8).
    pub saturation: f32,
    /// Card surface coverage alpha (0.15 .. 0.85).
    pub surface_alpha: f32,
}

/// Maps the 0..1 `glass_strength` setting to the blur/tint/rim/saturation ranges.
pub fn glass_params(strength: f32) -> GlassParams {
    let s = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    GlassParams {
        sigma: 8.0 + 27.0 * s,
        tint_alpha: 0.20 + 0.45 * s,
        rim_alpha: 0.18 + 0.32 * s,
        saturation: 1.2 + 0.6 * s,
        surface_alpha: 0.28 + 0.40 * s,
    }
}

/// Maps the 5 fine-grained HyperGlass sliders (all 0..1) into concrete blur/tint/rim/saturation/surface params.
pub fn glass_params_detailed(
    blur: f32,
    tint: f32,
    refraction: f32,
    saturation: f32,
    surface_opacity: f32,
) -> GlassParams {
    let clamp01 = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
    let b = clamp01(blur);
    let t = clamp01(tint);
    let r = clamp01(refraction);
    let s = clamp01(saturation);
    let o = clamp01(surface_opacity);
    GlassParams {
        sigma: 2.0 + 34.0 * b,
        tint_alpha: 0.10 + 0.58 * t,
        rim_alpha: 0.06 + 0.50 * r,
        saturation: 0.8 + 1.2 * s,
        surface_alpha: 0.12 + 0.72 * o,
    }
}

/// Center-crop source rectangle for an aspect-fill scale of `(iw, ih)` into `(dw, dh)`.
fn cover_source_rect(iw: usize, ih: usize, dw: usize, dh: usize) -> (usize, usize, usize, usize) {
    if iw == 0 || ih == 0 || dw == 0 || dh == 0 {
        return (0, 0, iw.max(1), ih.max(1));
    }
    let scale = (dw as f32 / iw as f32).max(dh as f32 / ih as f32);
    let crop_w = ((dw as f32 / scale).round() as usize).clamp(1, iw);
    let crop_h = ((dh as f32 / scale).round() as usize).clamp(1, ih);
    ((iw - crop_w) / 2, (ih - crop_h) / 2, crop_w, crop_h)
}

/// Loads `path`, center-crops it to `(dw, dh)` with nearest sampling and returns premultiplied
/// BGRA pixels at that size.
pub fn load_cover_pixels(path: &str, dw: usize, dh: usize) -> Result<Vec<u8>, String> {
    if dw == 0 || dh == 0 {
        return Err("Empty Liquid Glass backdrop size".to_string());
    }
    // SAFETY: COM is initialized by the UI thread. Buffers outlive the calls.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("Cannot open background image: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("Cannot read background image frame: {e}"))?;
        let converter: IWICFormatConverter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC converter unavailable: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("Unsupported background image format: {e}"))?;
        let (mut iw, mut ih) = (0u32, 0u32);
        converter
            .GetSize(&mut iw, &mut ih)
            .map_err(|e| format!("Cannot read background size: {e}"))?;
        if iw == 0 || ih == 0 || (iw as u64 * ih as u64) > 64_000_000 {
            return Err("Background image is too large or empty".to_string());
        }
        let mut src = vec![0u8; iw as usize * ih as usize * 4];
        converter
            .CopyPixels(
                std::ptr::null(),
                iw * 4,
                &mut src,
            )
            .map_err(|e| format!("Cannot read background pixels: {e}"))?;
        let (cx, cy, cw, ch) = cover_source_rect(iw as usize, ih as usize, dw, dh);
        let mut out = vec![0u8; dw * dh * 4];
        for y in 0..dh {
            let sy = cy + y * ch / dh;
            for x in 0..dw {
                let sx = cx + x * cw / dw;
                let si = (sy * iw as usize + sx) * 4;
                let di = (y * dw + x) * 4;
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
        Ok(out)
    }
}

/// Three-pass separable box blur (a fast Gaussian approximation) plus saturation adjustment.
pub fn blur_and_saturate(pixels: &mut [u8], w: usize, h: usize, sigma: f32, saturation: f32) {
    if w == 0 || h == 0 || pixels.len() < w * h * 4 || sigma <= 0.0 {
        return;
    }
    let radius = ((sigma * 1.2).round() as usize).clamp(1, 64);
    let mut a = pixels.to_vec();
    let mut b = vec![0u8; a.len()];
    for _ in 0..3 {
        box_blur_h(&a, &mut b, w, h, radius);
        box_blur_v(&b, &mut a, w, h, radius);
    }
    pixels.copy_from_slice(&a);
    let sat = if saturation.is_finite() {
        saturation.clamp(0.0, 3.0)
    } else {
        1.0
    };
    if (sat - 1.0).abs() < 0.01 {
        return;
    }
    for px in pixels.chunks_exact_mut(4) {
        let b = px[0] as f32;
        let g = px[1] as f32;
        let r = px[2] as f32;
        let luma = 0.114 * b + 0.587 * g + 0.299 * r;
        px[0] = (luma + (b - luma) * sat).clamp(0.0, 255.0) as u8;
        px[1] = (luma + (g - luma) * sat).clamp(0.0, 255.0) as u8;
        px[2] = (luma + (r - luma) * sat).clamp(0.0, 255.0) as u8;
    }
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    let edge = radius as i32;
    let count = (radius * 2 + 1) as i32;
    for y in 0..h {
        for c in 0..3 {
            let base = y * w * 4 + c;
            let mut sum = 0i32;
            for k in -edge..=edge {
                let sx = k.clamp(0, w as i32 - 1) as usize;
                sum += src[base + sx * 4] as i32;
            }
            for x in 0..w {
                dst[base + x * 4] = (sum / count) as u8;
                let out_x = (x as i32 - edge).clamp(0, w as i32 - 1) as usize;
                let in_x = (x as i32 + edge + 1).clamp(0, w as i32 - 1) as usize;
                sum += src[base + in_x * 4] as i32 - src[base + out_x * 4] as i32;
            }
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    let edge = radius as i32;
    let count = (radius * 2 + 1) as i32;
    for x in 0..w {
        for c in 0..3 {
            let base = x * 4 + c;
            let mut sum = 0i32;
            for k in -edge..=edge {
                let sy = k.clamp(0, h as i32 - 1) as usize;
                sum += src[base + sy * w * 4] as i32;
            }
            for y in 0..h {
                dst[base + y * w * 4] = (sum / count) as u8;
                let out_y = (y as i32 - edge).clamp(0, h as i32 - 1) as usize;
                let in_y = (y as i32 + edge + 1).clamp(0, h as i32 - 1) as usize;
                sum += src[base + in_y * w * 4] as i32 - src[base + out_y * w * 4] as i32;
            }
        }
    }
}
