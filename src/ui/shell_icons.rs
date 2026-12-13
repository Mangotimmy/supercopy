//! Windows Shell File Icon Cache (`src/ui/shell_icons.rs`).
//!
//! Queries `SHGetFileInfoW` to fetch native Windows Explorer icons for files and folders:
//! - For local existing per-file icon types (`.exe`, `.lnk`, `.ico`, `.msi`, `.cur`, `.scr`),
//!   queries `SHGetFileInfoW` against the real file path (without `SHGFI_USEFILEATTRIBUTES`)
//!   so embedded application icons (e.g. WinRAR, setup installers) match Windows Explorer exactly.
//! - For all other extensions, remote URLs, or non-existent paths, queries fast attribute-only
//!   (`SHGFI_USEFILEATTRIBUTES`) icons keyed by extension or `":dir"`.
//! - Supports both `Small` (16 px) and `Large` (32 px) GPU-resident `ID2D1Bitmap` textures
//!   (LRU-capped at 512 entries, automatically cleared on D2D device loss).

use std::collections::HashMap;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1RenderTarget, D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
    SHGFI_USEFILEATTRIBUTES,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON};

const SMALL_ICON_PX: u32 = 16;
const LARGE_ICON_PX: u32 = 32;
const MAX_CACHE_ENTRIES: usize = 512;

/// Per-target Direct2D cache of Windows Shell icons keyed by `(is_large, key)`.
#[derive(Default)]
pub struct ShellIconCache {
    bitmaps: HashMap<(bool, String), (u64, Option<ID2D1Bitmap>)>,
    access_seq: u64,
    wic_factory: Option<IWICImagingFactory>,
    wic_init_tried: bool,
}

impl ShellIconCache {
    pub fn new() -> Self {
        Self {
            bitmaps: HashMap::new(),
            access_seq: 0,
            wic_factory: None,
            wic_init_tried: false,
        }
    }

    fn wic(&mut self) -> Option<&IWICImagingFactory> {
        if !self.wic_init_tried {
            self.wic_init_tried = true;
            // SAFETY: COM is initialized on the UI thread; failure cleanly falls back to GDI DIB.
            self.wic_factory = unsafe {
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()
            };
        }
        self.wic_factory.as_ref()
    }

    /// Drops all cached `ID2D1Bitmap`s (must be called whenever the D2D render target is recreated).
    pub fn clear(&mut self) {
        self.bitmaps.clear();
    }

    /// Returns a cached small (16px) Direct2D bitmap by filename/extension (legacy helper).
    pub fn get_or_load(
        &mut self,
        target: &ID2D1RenderTarget,
        name: &str,
        is_dir: bool,
    ) -> Option<ID2D1Bitmap> {
        self.get_or_load_path(target, name, None, is_dir, false)
    }

    /// Returns a cached Direct2D bitmap for the given file/folder, optionally using `full_path`
    /// to extract real embedded Explorer icons for local `.exe`/`.lnk`/`.ico`/`.msi` files.
    pub fn get_or_load_path(
        &mut self,
        target: &ID2D1RenderTarget,
        name: &str,
        full_path: Option<&str>,
        is_dir: bool,
        large: bool,
    ) -> Option<ID2D1Bitmap> {
        // Compute candidate cache key WITHOUT touching the filesystem first!
        let candidate_local = candidate_real_icon_path(name, full_path, is_dir);
        let key = if let Some(ref p) = candidate_local {
            format!("path:{}", p.to_ascii_lowercase())
        } else {
            cache_key(name, is_dir)
        };
        let map_key = (large, key.clone());
        self.access_seq = self.access_seq.wrapping_add(1);
        let seq = self.access_seq;
        if let Some((last_used, entry)) = self.bitmaps.get_mut(&map_key) {
            *last_used = seq;
            return entry.clone();
        }
        if self.bitmaps.len() >= MAX_CACHE_ENTRIES {
            // LRU eviction: drop the oldest half by access_seq so visible icons stay hot.
            let mut by_age: Vec<(u64, (bool, String))> = self
                .bitmaps
                .iter()
                .map(|(k, (ts, _))| (*ts, k.clone()))
                .collect();
            by_age.sort_unstable_by_key(|(ts, _)| *ts);
            for (_, k) in by_age.into_iter().take(MAX_CACHE_ENTRIES / 2) {
                self.bitmaps.remove(&k);
            }
        }
        let wic = self.wic().cloned();
        let bmp = if let Some(ref real_path) = candidate_local {
            if is_fixed_local_file(real_path) {
                load_shell_icon_real_path(target, wic.as_ref(), real_path, large).or_else(|| {
                    load_shell_icon_bitmap(
                        target,
                        wic.as_ref(),
                        &cache_key(name, is_dir),
                        is_dir,
                        large,
                    )
                })
            } else {
                load_shell_icon_bitmap(
                    target,
                    wic.as_ref(),
                    &cache_key(name, is_dir),
                    is_dir,
                    large,
                )
            }
        } else {
            load_shell_icon_bitmap(target, wic.as_ref(), &key, is_dir, large)
        };
        self.bitmaps.insert(map_key, (seq, bmp.clone()));
        bmp
    }
}

/// Pure string check (zero filesystem I/O): returns a cleaned local drive path (`C:\...`)
/// when the file type can carry per-file embedded icons.
fn candidate_real_icon_path(name: &str, full_path: Option<&str>, is_dir: bool) -> Option<String> {
    if is_dir {
        return None;
    }
    let raw = full_path?.trim();
    if raw.is_empty() || crate::core::path_utils::is_remote_url(raw) {
        return None;
    }
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let bytes = clean.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let ext = Path::new(if name.is_empty() { clean } else { name })
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "exe" | "lnk" | "ico" | "msi" | "cur" | "scr") {
        return None;
    }
    Some(clean.to_owned())
}

/// Returns true only if `clean` resides on a local `DRIVE_FIXED` volume and exists as a file.
/// Prevents mapped network/WebDAV drives (`Z:\...`) from stalling `WM_PAINT`.
fn is_fixed_local_file(clean: &str) -> bool {
    let bytes = clean.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return false;
    }
    let root: [u16; 4] = [bytes[0] as u16, b':' as u16, b'\\' as u16, 0];
    let drive_type = unsafe {
        windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))
    };
    if drive_type != 3 {
        // Not DRIVE_FIXED (skip network, removable, CD-ROM, unknown)
        return false;
    }
    Path::new(clean).is_file()
}

fn cache_key(name: &str, is_dir: bool) -> String {
    if is_dir {
        return ":dir".to_owned();
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() {
        ":file".to_owned()
    } else {
        format!(".{ext}")
    }
}

fn load_shell_icon_real_path(
    target: &ID2D1RenderTarget,
    wic: Option<&IWICImagingFactory>,
    real_path: &str,
    large: bool,
) -> Option<ID2D1Bitmap> {
    let mut wide: Vec<u16> = real_path.encode_utf16().collect();
    wide.push(0);
    let size_flag = if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
    let icon_px = if large { LARGE_ICON_PX } else { SMALL_ICON_PX };
    let mut shfi = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR::from_raw(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | size_flag,
        )
    };
    let hicon = shfi.hIcon;
    if ok == 0 || hicon.is_invalid() {
        return None;
    }
    let bitmap = hicon_to_d2d_bitmap(target, wic, hicon, icon_px);
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    bitmap
}

fn load_shell_icon_bitmap(
    target: &ID2D1RenderTarget,
    wic: Option<&IWICImagingFactory>,
    key: &str,
    is_dir: bool,
    large: bool,
) -> Option<ID2D1Bitmap> {
    let dummy_path = if is_dir {
        "folder".to_owned()
    } else if key.starts_with('.') {
        format!("file{key}")
    } else {
        "file".to_owned()
    };
    let mut wide: Vec<u16> = dummy_path.encode_utf16().collect();
    wide.push(0);

    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let size_flag = if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
    let icon_px = if large { LARGE_ICON_PX } else { SMALL_ICON_PX };
    let mut shfi = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR::from_raw(wide.as_ptr()),
            attrs,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | size_flag | SHGFI_USEFILEATTRIBUTES,
        )
    };
    let hicon = shfi.hIcon;
    if ok == 0 || hicon.is_invalid() {
        return None;
    }
    let bitmap = hicon_to_d2d_bitmap(target, wic, hicon, icon_px);
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    bitmap
}

fn hicon_to_d2d_bitmap_wic(
    target: &ID2D1RenderTarget,
    wic: &IWICImagingFactory,
    icon: HICON,
) -> Option<ID2D1Bitmap> {
    unsafe {
        let wic_bmp = wic.CreateBitmapFromHICON(icon).ok()?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &wic_bmp,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        target.CreateBitmapFromWicBitmap(&converter, Some(&props)).ok()
    }
}

fn hicon_to_d2d_bitmap(
    target: &ID2D1RenderTarget,
    wic: Option<&IWICImagingFactory>,
    icon: HICON,
    icon_px: u32,
) -> Option<ID2D1Bitmap> {
    if let Some(factory) = wic {
        if let Some(bmp) = hicon_to_d2d_bitmap_wic(target, factory, icon) {
            return Some(bmp);
        }
    }
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = icon_px as i32;
        bmi.bmiHeader.biHeight = -(icon_px as i32); // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };
        if dib.is_invalid() || bits_ptr.is_null() {
            let _ = DeleteDC(hdc);
            return None;
        }

        let byte_len = (icon_px * icon_px * 4) as usize;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

        let old = SelectObject(hdc, HGDIOBJ(dib.0));
        let _ = DrawIconEx(
            hdc,
            0,
            0,
            icon,
            icon_px as i32,
            icon_px as i32,
            0,
            None,
            DI_NORMAL,
        );

        let mut pixels = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len).to_vec();
        // Premultiply alpha for D2D1_ALPHA_MODE_PREMULTIPLIED.
        for chunk in pixels.chunks_exact_mut(4) {
            let a = chunk[3] as u16;
            if a < 255 {
                chunk[0] = ((chunk[0] as u16 * a + 127) / 255) as u8;
                chunk[1] = ((chunk[1] as u16 * a + 127) / 255) as u8;
                chunk[2] = ((chunk[2] as u16 * a + 127) / 255) as u8;
            }
        }

        let _ = SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(hdc);

        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        target
            .CreateBitmap(
                D2D_SIZE_U {
                    width: icon_px,
                    height: icon_px,
                },
                Some(pixels.as_ptr() as *const core::ffi::c_void),
                icon_px * 4,
                &props,
            )
            .ok()
    }
}
