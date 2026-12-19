//! Smart Direct2D Auto-Upgrade Engine, GPU Resource Cache & DirectWrite Layout Cache
//! (`src/ui/d2d_backend.rs`).
//!
//! Implements a three-tier progressive Direct2D rendering backend for GPU/Hybrid modes while
//! keeping `ComputeMode::Cpu` 100% D3D11-free and guaranteeing single-binary Windows 7 SP1
//! loader safety via dynamic `LoadLibraryW` + `GetProcAddress`:
//!
//! - **Tier 3 (`D2dTier::Tier3D2d13`)**: `ID2D1DeviceContext3` + `IDXGISwapChain1` +
//!   `ID2D1SpriteBatch` (Windows 10+)
//! - **Tier 2 (`D2dTier::Tier2D2d11`)**: `ID2D1DeviceContext` + `IDXGISwapChain1` +
//!   `ID2D1Effect` (`CLSID_D2D1GaussianBlur`, `CLSID_D2D1Shadow`) + `ID2D1Bitmap1`
//!   (Windows 8+ & Win7 SP1 with KB2670838)
//! - **Tier 1 (`D2dTier::Tier1D2d10Fallback`)**: `ID2D1HwndRenderTarget` automatic fallback
//!   (unpatched Win7 SP1 / legacy GPUs)
//! - **CPU Software (`D2dTier::CpuSoftware`)**: `ID2D1DCRenderTarget` + GDI backbuffer
//!   (zero D3D11/DXGI loaded)

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windows::core::{Interface, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Shadow, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device,
    ID2D1DeviceContext, ID2D1DeviceContext3, ID2D1Effect, ID2D1Factory, ID2D1Factory1, ID2D1Image,
    ID2D1LinearGradientBrush, ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1SpriteBatch, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT, D2D1_PROPERTY_TYPE_VECTOR4,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION,
    D2D1_SHADOW_PROP_COLOR, D2D1_SPRITE_OPTIONS_NONE,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_9_3,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_NONE, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_SWAP_EFFECT_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

use crate::platform::gpu_compute::ComputeMode;
use crate::ui::theme;

/// Direct2D backend tier selected by Smart Auto-Detect & Progressive Upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum D2dTier {
    /// Windows 10+: `ID2D1DeviceContext3` + `IDXGISwapChain1` + `ID2D1SpriteBatch`.
    Tier3D2d13,
    /// Windows 8+ / Win7 SP1+KB2670838: `ID2D1DeviceContext` + `IDXGISwapChain1` + `ID2D1Effect`.
    Tier2D2d11,
    /// Unpatched Win7 SP1 / legacy GPU fallback: `ID2D1HwndRenderTarget`.
    Tier1D2d10Fallback,
    /// Pure CPU Software mode: `ID2D1DCRenderTarget` + GDI BitBlt (zero D3D11/DXGI).
    CpuSoftware,
}

impl D2dTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tier3D2d13 => "Tier 3: D2D 1.3",
            Self::Tier2D2d11 => "Tier 2: D2D 1.1",
            Self::Tier1D2d10Fallback => "Tier 1: D2D 1.0 Fallback",
            Self::CpuSoftware => "CPU Software (GDI + D2D-SW)",
        }
    }

    pub fn supports_d2d11_effects(self) -> bool {
        matches!(self, Self::Tier3D2d13 | Self::Tier2D2d11)
    }

    pub fn supports_sprite_batch(self) -> bool {
        matches!(self, Self::Tier3D2d13)
    }
}

/// Hardware/software adapter probe metadata (queried from `IDXGIAdapter1::GetDesc1`).
#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub description: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub flags: u32,
    pub is_software_or_remote: bool,
    pub windows_build: u32,
}

impl Default for AdapterInfo {
    fn default() -> Self {
        Self {
            description: "Unknown Adapter".to_owned(),
            vendor_id: 0,
            device_id: 0,
            flags: 0,
            is_software_or_remote: false,
            windows_build: query_windows_build(),
        }
    }
}

/// Pure-data software/remote classification helper (unit-testable without a GPU).
pub fn classify_software_or_remote(
    vendor_id: u32,
    device_id: u32,
    adapter_flags: u32,
    is_remote_session: bool,
) -> bool {
    let flag_sw = (adapter_flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
    let ms_basic_render = vendor_id == 0x1414 && device_id == 0x008C;
    flag_sw || ms_basic_render || is_remote_session
}

/// Live telemetry snapshot shared between `Renderer` and the Settings DEV HUD so both always
/// display the genuine, latched runtime tier, DXGI adapter, and compute mode.
#[derive(Debug, Clone)]
pub struct D2dTelemetrySnapshot {
    pub tier: D2dTier,
    pub render_mode: ComputeMode,
    pub adapter_name: String,
    pub is_software_or_remote: bool,
    pub uses_mica_backdrop: bool,
    pub recreate_count: u32,
}

impl Default for D2dTelemetrySnapshot {
    fn default() -> Self {
        Self {
            tier: D2dTier::Tier1D2d10Fallback,
            render_mode: ComputeMode::Gpu,
            adapter_name: "Probing...".to_owned(),
            is_software_or_remote: false,
            uses_mica_backdrop: false,
            recreate_count: 0,
        }
    }
}

static TELEMETRY: OnceLock<Mutex<D2dTelemetrySnapshot>> = OnceLock::new();

pub fn publish_telemetry(snapshot: D2dTelemetrySnapshot) {
    let lock = TELEMETRY.get_or_init(|| Mutex::new(D2dTelemetrySnapshot::default()));
    if let Ok(mut guard) = lock.lock() {
        *guard = snapshot;
    }
}

pub fn current_telemetry() -> D2dTelemetrySnapshot {
    let lock = TELEMETRY.get_or_init(|| Mutex::new(D2dTelemetrySnapshot::default()));
    lock.lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

// ---- Dynamic Win32/NT/D2D/DComp loaders (Win7 SP1 binary loader safety) ----------------------

#[repr(C)]
struct RtlOsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

type FnRtlGetVersion = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;

/// Queries the true Windows build number via `ntdll!RtlGetVersion` (unaffected by version lies
/// and safe on Windows 7 SP1 through Windows 11).
pub fn query_windows_build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| unsafe {
        let dll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
        let Ok(hmod) = LoadLibraryW(PCWSTR::from_raw(dll.as_ptr())) else {
            return 0;
        };
        let Some(sym) = GetProcAddress(hmod, PCSTR::from_raw(b"RtlGetVersion\0".as_ptr())) else {
            return 0;
        };
        let rtl_get_version: FnRtlGetVersion = std::mem::transmute(sym);
        let mut info = RtlOsVersionInfoW {
            dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
            dw_major_version: 0,
            dw_minor_version: 0,
            dw_build_number: 0,
            dw_platform_id: 0,
            sz_csd_version: [0; 128],
        };
        if rtl_get_version(&mut info) == 0 {
            info.dw_build_number
        } else {
            0
        }
    })
}

/// Applies or disables Windows 11 system backdrop (`DWMWA_SYSTEMBACKDROP_TYPE = 38`) ONLY when
/// `RtlGetVersion` build >= 22000. Keeps DWM margins at `(0, 0, 1, 0)` when disabled so native
/// Win32 GDI child controls (`settings_view`, `search_edit`) never suffer `alpha = 0` washout.
/// Safe no-op on Windows 7/8/10.
pub fn apply_win11_system_backdrop(hwnd: HWND, enable: bool) -> bool {
    if hwnd.is_invalid() || query_windows_build() < 22000 {
        return false;
    }
    // DWMSBT_MAINWINDOW = 2 (Mica), DWMSBT_NONE = 1
    let backdrop_type: u32 = if enable { 2 } else { 1 };
    let margins = if enable {
        windows::Win32::UI::Controls::MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        }
    } else {
        windows::Win32::UI::Controls::MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        }
    };
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &margins);
        DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &backdrop_type as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    }
}

// ---- Double-buffer dirty-rect helper ---------------------------------------------------------

/// Computes the union of two optional Win32 `RECT`s clamped to `(0, 0, width, height)`.
/// Used for double-buffer dirty-rect tracking (`dirty_rect_prev ∪ dirty_rect_curr`).
///
/// Semantics:
/// - `None` means "full frame" (either the current frame requests a full redraw, or the previous
///   frame was a full redraw so the other swapchain backbuffer may differ anywhere).
/// - Therefore, a partial dirty rect is returned **only** when BOTH `prev` and `curr` are `Some`.
///   Otherwise returns `None` to force a full-frame paint & present with zero stale ghosting.
pub fn union_dirty_rects(
    prev: Option<RECT>,
    curr: Option<RECT>,
    width: i32,
    height: i32,
) -> Option<RECT> {
    let (Some(a), Some(b)) = (prev, curr) else {
        return None;
    };
    let combined = RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    };
    let clamped = RECT {
        left: combined.left.clamp(0, width.max(0)),
        top: combined.top.clamp(0, height.max(0)),
        right: combined.right.clamp(0, width.max(0)),
        bottom: combined.bottom.clamp(0, height.max(0)),
    };
    if clamped.right > clamped.left && clamped.bottom > clamped.top {
        Some(clamped)
    } else {
        None
    }
}

/// Returns true when an HRESULT indicates DXGI/D2D device removal or recreation is required.
pub fn is_device_lost_hr(hr: HRESULT) -> bool {
    hr == windows::Win32::Foundation::D2DERR_RECREATE_TARGET
        || hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
}

// ---- Batched Tier 3 `ID2D1SpriteBatch` queue (groups identical icon bitmaps) -----------------

#[derive(Default)]
struct IconSpriteQueue {
    active: bool,
    entries: Vec<(usize, ID2D1Bitmap, D2D_RECT_F)>,
    scratch_rects: Vec<D2D_RECT_F>,
}

// ---- D2dBackend (Tier 2 / Tier 3 DXGI + Direct2D 1.1/1.3 pipeline) ---------------------------

pub struct D2dBackend {
    pub tier: D2dTier,
    pub adapter: AdapterInfo,
    pub d3d_device: ID3D11Device,
    pub d2d_device: ID2D1Device,
    pub dc: ID2D1DeviceContext,
    pub dc3: Option<ID2D1DeviceContext3>,
    pub sprite_batch: Option<ID2D1SpriteBatch>,
    sprite_queue: std::cell::RefCell<IconSpriteQueue>,
    pub swap_chain: IDXGISwapChain1,
    pub target_bitmap: Option<ID2D1Bitmap1>,
    _dcomp_device: Option<IDCompositionDevice>,
    _dcomp_target: Option<IDCompositionTarget>,
    _dcomp_visual: Option<IDCompositionVisual>,
    pub uses_composition_alpha: bool,
    pub system_backdrop_active: bool,
    pub dirty_rect_prev: Option<RECT>,
    pub dirty_rect_curr: Option<RECT>,
    pub has_presented_full_frame: bool,
    pub width: u32,
    pub height: u32,
}

impl D2dBackend {
    /// Attempts to construct a Tier 3 (D2D 1.3) or Tier 2 (D2D 1.1) hardware-accelerated
    /// Direct2D + DXGI 1.2 backend bound to the caller's shared `ID2D1Factory`.
    /// Sharing the factory guarantees stroke styles and path geometries created on `factory`
    /// never fail `EndDraw()` with `D2DERR_WRONG_FACTORY`.
    /// Returns `Err(reason)` when any component is unavailable so the caller can cleanly fall
    /// back to Tier 1 (`ID2D1HwndRenderTarget`).
    pub fn try_create(
        factory: &ID2D1Factory,
        hwnd: HWND,
        width: u32,
        height: u32,
        dpi: u32,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("zero-sized client area".to_owned());
        }
        let factory1: ID2D1Factory1 = factory
            .cast()
            .map_err(|_| "ID2D1Factory1 unavailable (unpatched Win7 SP1)".to_owned())?;

        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
            D3D_FEATURE_LEVEL_9_3,
        ];
        let (d3d_device, _d3d_ctx, _fl) = unsafe {
            crate::platform::gpu_compute::dynamic_d3d11_create_device(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                &feature_levels,
            )
        }
        .map_err(|hr| format!("D3D11CreateDevice failed (0x{:08X})", hr.0 as u32))?;

        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| format!("QueryInterface IDXGIDevice failed: {e}"))?;
        let dxgi_adapter = unsafe { dxgi_device.GetAdapter() }
            .map_err(|e| format!("IDXGIDevice::GetAdapter failed: {e}"))?;

        let windows_build = query_windows_build();
        let is_remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 };
        let adapter = if let Ok(adapter1) = dxgi_adapter.cast::<IDXGIAdapter1>() {
            if let Ok(desc) = unsafe { adapter1.GetDesc1() } {
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let is_sw = classify_software_or_remote(
                    desc.VendorId,
                    desc.DeviceId,
                    desc.Flags,
                    is_remote,
                );
                AdapterInfo {
                    description: name,
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    flags: desc.Flags,
                    is_software_or_remote: is_sw,
                    windows_build,
                }
            } else {
                AdapterInfo {
                    is_software_or_remote: is_remote,
                    windows_build,
                    ..AdapterInfo::default()
                }
            }
        } else {
            AdapterInfo {
                is_software_or_remote: is_remote,
                windows_build,
                ..AdapterInfo::default()
            }
        };

        let dxgi_factory: IDXGIFactory2 = unsafe { dxgi_adapter.GetParent() }
            .map_err(|e| format!("IDXGIFactory2 unavailable: {e}"))?;

        let d2d_device = unsafe { factory1.CreateDevice(&dxgi_device) }
            .map_err(|e| format!("ID2D1Factory1::CreateDevice failed: {e}"))?;
        let dc = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .map_err(|e| format!("CreateDeviceContext failed: {e}"))?;

        // On Windows 11 22H2+ (build >= 22621), create a single permanent DirectComposition
        // premultiplied-alpha swapchain from startup (`topmost = false` so native WS_CHILD
        // EDITs composite cleanly on top). Never mixing `CreateSwapChainForHwnd` and
        // `CreateSwapChainForComposition` on the same HWND eliminates frozen ghost frames
        // when switching between Solid, Liquid Glass, Mica, Mica Alt, and Acrylic.
        let (swap_chain, dcomp_device, dcomp_target, dcomp_visual, uses_composition_alpha) =
            if windows_build >= 22621 {
                match Self::create_composition_swapchain(
                    &dxgi_factory,
                    &d3d_device,
                    &dxgi_device,
                    hwnd,
                    width,
                    height,
                ) {
                    Ok((sc, dev, tgt, vis)) => (sc, Some(dev), Some(tgt), Some(vis), true),
                    Err(_) => {
                        let _ = apply_win11_system_backdrop(hwnd, false);
                        let sc = Self::create_hwnd_swapchain(
                            &dxgi_factory,
                            &d3d_device,
                            hwnd,
                            width,
                            height,
                        )?;
                        (sc, None, None, None, false)
                    }
                }
            } else {
                let _ = apply_win11_system_backdrop(hwnd, false);
                let sc = Self::create_hwnd_swapchain(
                    &dxgi_factory,
                    &d3d_device,
                    hwnd,
                    width,
                    height,
                )?;
                (sc, None, None, None, false)
            };

        let dc3 = dc.cast::<ID2D1DeviceContext3>().ok();
        let sprite_batch = dc3
            .as_ref()
            .and_then(|c3| unsafe { c3.CreateSpriteBatch().ok() });
        let tier = if dc3.is_some() && sprite_batch.is_some() {
            D2dTier::Tier3D2d13
        } else {
            D2dTier::Tier2D2d11
        };

        let mut backend = Self {
            tier,
            adapter,
            d3d_device,
            d2d_device,
            dc,
            dc3,
            sprite_batch,
            sprite_queue: std::cell::RefCell::new(IconSpriteQueue::default()),
            swap_chain,
            target_bitmap: None,
            _dcomp_device: dcomp_device,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            uses_composition_alpha,
            system_backdrop_active: false,
            dirty_rect_prev: None,
            dirty_rect_curr: None,
            has_presented_full_frame: false,
            width,
            height,
        };
        backend.bind_backbuffer(dpi)?;
        Ok(backend)
    }

    fn create_composition_swapchain(
        dxgi_factory: &IDXGIFactory2,
        d3d_device: &ID3D11Device,
        dxgi_device: &IDXGIDevice,
        hwnd: HWND,
        width: u32,
        height: u32,
    ) -> Result<
        (
            IDXGISwapChain1,
            IDCompositionDevice,
            IDCompositionTarget,
            IDCompositionVisual,
        ),
        String,
    > {
        use windows::core::{Interface, GUID, PCSTR, PCWSTR};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_PREMULTIPLIED;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

        type DCompositionCreateDeviceFn = unsafe extern "system" fn(
            dxgi_device: *mut core::ffi::c_void,
            iid: *const GUID,
            dcomp_device: *mut *mut core::ffi::c_void,
        ) -> HRESULT;

        let wide: Vec<u16> = "dcomp.dll\0".encode_utf16().collect();
        let module = unsafe { LoadLibraryW(PCWSTR::from_raw(wide.as_ptr())) }
            .map_err(|e| format!("LoadLibraryW(dcomp.dll) failed: {e}"))?;
        let proc = unsafe { GetProcAddress(module, PCSTR::from_raw(b"DCompositionCreateDevice\0".as_ptr())) }
            .ok_or_else(|| "DCompositionCreateDevice not found in dcomp.dll".to_string())?;
        let create_fn: DCompositionCreateDeviceFn = unsafe { std::mem::transmute(proc) };

        let mut raw_dev: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { create_fn(dxgi_device.as_raw(), &IDCompositionDevice::IID, &mut raw_dev) };
        if hr.is_err() || raw_dev.is_null() {
            return Err(format!("DCompositionCreateDevice failed: 0x{:08X}", hr.0 as u32));
        }
        let dcomp_device: IDCompositionDevice = unsafe { IDCompositionDevice::from_raw(raw_dev) };

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain = unsafe {
            dxgi_factory.CreateSwapChainForComposition(d3d_device, &desc, None)
        }
        .map_err(|e| format!("CreateSwapChainForComposition failed: {e}"))?;

        // topmost = false places the D2D visual BEHIND native Win32 WS_CHILD controls (EDITs)
        // while letting DWM Mica / Mica Alt / Acrylic shine through transparent pixels.
        let target = unsafe { dcomp_device.CreateTargetForHwnd(hwnd, false) }
            .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
        let visual = unsafe { dcomp_device.CreateVisual() }
            .map_err(|e| format!("CreateVisual failed: {e}"))?;
        unsafe {
            visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent failed: {e}"))?;
            target
                .SetRoot(&visual)
                .map_err(|e| format!("SetRoot failed: {e}"))?;
            dcomp_device
                .Commit()
                .map_err(|e| format!("DComposition Commit failed: {e}"))?;
        }
        Ok((swap_chain, dcomp_device, target, visual))
    }

    /// Switches live between Windows 11 DirectComposition transparent backdrop
    /// (`mica`, `mica_alt`, `acrylic`) and opaque HWND swapchain (`solid`, `liquid_glass`).
    pub fn set_backdrop_material(
        &mut self,
        hwnd: HWND,
        material: &str,
        _dpi: u32,
    ) -> Result<bool, String> {
        self.system_backdrop_active = false;
        self.has_presented_full_frame = false;
        self.dirty_rect_prev = None;
        self.dirty_rect_curr = None;
        if hwnd.is_invalid() || query_windows_build() < 22621 {
            return Ok(false);
        }
        let requested = match material {
            "mica" => 2i32,
            "acrylic" => 3,
            "mica_alt" => 4,
            _ => 1,
        };
        let enabled = requested != 1 && self.uses_composition_alpha && system_transparency_enabled();
        let apply = |active: bool| unsafe {
            let margins = if active {
                windows::Win32::UI::Controls::MARGINS {
                    cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1,
                }
            } else {
                windows::Win32::UI::Controls::MARGINS {
                    cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0,
                }
            };
            let backdrop = if active { requested } else { 1 };
            windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &margins)?;
            DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(38), (&backdrop as *const i32).cast(), 4)
        };
        if let Err(error) = apply(enabled) {
            let _ = apply(false);
            return Err(error.to_string());
        }
        self.system_backdrop_active = enabled;
        Ok(enabled)
    }

    fn create_hwnd_swapchain(
        dxgi_factory: &IDXGIFactory2,
        d3d_device: &ID3D11Device,
        hwnd: HWND,
        width: u32,
        height: u32,
    ) -> Result<IDXGISwapChain1, String> {
        let mut desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        unsafe {
            dxgi_factory
                .CreateSwapChainForHwnd(d3d_device, hwnd, &desc, None, None)
                .or_else(|_| {
                    // Win7 SP1 + KB2670838 does not support FLIP_SEQUENTIAL / SCALING_NONE on HWND.
                    desc.Scaling = DXGI_SCALING_STRETCH;
                    desc.SwapEffect = DXGI_SWAP_EFFECT_SEQUENTIAL;
                    dxgi_factory.CreateSwapChainForHwnd(d3d_device, hwnd, &desc, None, None)
                })
        }
        .map_err(|e| format!("CreateSwapChainForHwnd failed: {e}"))
    }

    pub fn bind_backbuffer(&mut self, dpi: u32) -> Result<(), String> {
        let surface: IDXGISurface = unsafe { self.swap_chain.GetBuffer(0) }
            .map_err(|e| format!("SwapChain::GetBuffer(0) failed: {e}"))?;
        let alpha_mode = if self.uses_composition_alpha {
            D2D1_ALPHA_MODE_PREMULTIPLIED
        } else {
            D2D1_ALPHA_MODE_IGNORE
        };
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: alpha_mode,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let bmp = unsafe { self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }
            .map_err(|e| format!("CreateBitmapFromDxgiSurface failed: {e}"))?;
        unsafe {
            self.dc.SetTarget(&bmp);
            self.dc.SetDpi(dpi as f32, dpi as f32);
        }
        self.target_bitmap = Some(bmp);
        self.has_presented_full_frame = false;
        self.dirty_rect_prev = None;
        self.dirty_rect_curr = None;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), HRESULT> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        unsafe {
            self.dc.SetTarget(None);
        }
        self.target_bitmap = None;
        unsafe {
            self.swap_chain
                .ResizeBuffers(
                    2,
                    width,
                    height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
                )
                .map_err(|e| e.code())?;
        }
        self.width = width;
        self.height = height;
        self.bind_backbuffer(dpi)
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        Ok(())
    }

    /// Presents the current frame via `IDXGISwapChain1::Present1`.
    /// When a dirty rect is tracked and a full frame has already been presented, passes the
    /// union of `dirty_rect_prev` and `dirty_rect_curr` to prevent double-buffer ghosting.
    pub fn present(&mut self) -> Result<(), HRESULT> {
        let union = if self.has_presented_full_frame {
            union_dirty_rects(
                self.dirty_rect_prev,
                self.dirty_rect_curr,
                self.width as i32,
                self.height as i32,
            )
        } else {
            None
        };

        let hr = unsafe {
            if let Some(mut dirty) = union {
                let params = DXGI_PRESENT_PARAMETERS {
                    DirtyRectsCount: 1,
                    pDirtyRects: &mut dirty,
                    pScrollRect: std::ptr::null_mut(),
                    pScrollOffset: std::ptr::null_mut(),
                };
                self.swap_chain.Present1(1, DXGI_PRESENT(0), &params)
            } else {
                let params = DXGI_PRESENT_PARAMETERS::default();
                self.swap_chain.Present1(1, DXGI_PRESENT(0), &params)
            }
        };

        if hr.is_err() {
            return Err(hr);
        }

        if union.is_none() {
            self.has_presented_full_frame = true;
        }
        self.dirty_rect_prev = self.dirty_rect_curr;
        self.dirty_rect_curr = None;
        Ok(())
    }

    /// Returns the active dirty clip rectangle (in DIPs) if a partial-frame present is active.
    pub fn active_dirty_clip_dip(&self, dpi: u32) -> Option<D2D_RECT_F> {
        if !self.has_presented_full_frame {
            return None;
        }
        let u = union_dirty_rects(
            self.dirty_rect_prev,
            self.dirty_rect_curr,
            self.width as i32,
            self.height as i32,
        )?;
        // If dirty rect covers nearly the whole viewport, skip clipping overhead.
        let dw = (u.right - u.left).max(0) as u32;
        let dh = (u.bottom - u.top).max(0) as u32;
        if dw + 4 >= self.width && dh + 4 >= self.height {
            return None;
        }
        let scale = (dpi.max(96) as f32) / 96.0;
        Some(D2D_RECT_F {
            left: u.left as f32 / scale,
            top: u.top as f32 / scale,
            right: u.right as f32 / scale,
            bottom: u.bottom as f32 / scale,
        })
    }

    /// Records a dirty rect (in pixels) for the next frame; `None` requests a full-frame present.
    pub fn set_dirty_rect(&mut self, rect: Option<RECT>) {
        self.dirty_rect_curr = match (self.dirty_rect_curr, rect) {
            (_, None) => None,
            (None, Some(r)) => Some(r),
            (Some(a), Some(b)) => Some(RECT {
                left: a.left.min(b.left),
                top: a.top.min(b.top),
                right: a.right.max(b.right),
                bottom: a.bottom.max(b.bottom),
            }),
        };
    }

    /// Begins a batched Tier 3 `ID2D1SpriteBatch` icon pass for a list/table loop.
    pub fn begin_icon_batch(&self) {
        if self.dc3.is_none() || self.sprite_batch.is_none() {
            return;
        }
        let mut q = self.sprite_queue.borrow_mut();
        q.entries.clear();
        q.active = true;
    }

    /// Queues an icon into the active Tier 3 `ID2D1SpriteBatch` pass, or draws immediately when
    /// no batch pass is open. Returns `true` if handled on Tier 3, `false` to fall back.
    pub fn queue_icon_sprite(&self, bmp: &ID2D1Bitmap, dest: D2D_RECT_F) -> bool {
        if self.dc3.is_none() || self.sprite_batch.is_none() {
            return false;
        }
        {
            let mut q = self.sprite_queue.borrow_mut();
            if q.active {
                let key = bmp.as_raw() as usize;
                q.entries.push((key, bmp.clone(), dest));
                return true;
            }
        }
        self.draw_icon_sprite(bmp, dest)
    }

    /// Flushes all queued list icons, grouping identical `ID2D1Bitmap` textures into a single
    /// `ID2D1DeviceContext3::DrawSpriteBatch` call per unique icon bitmap (and toggling
    /// `D2D1_ANTIALIAS_MODE_ALIASED` only once for the entire pass).
    pub fn flush_icon_batch(&self) {
        let mut q = self.sprite_queue.borrow_mut();
        if !q.active {
            return;
        }
        q.active = false;
        if q.entries.is_empty() {
            return;
        }
        let (Some(dc3), Some(batch)) = (self.dc3.as_ref(), self.sprite_batch.as_ref()) else {
            q.entries.clear();
            return;
        };
        // Group identical COM bitmap pointers together so e.g. 50 folder icons = 1 draw call.
        q.entries.sort_unstable_by_key(|(key, _, _)| *key);
        let q_ref = &mut *q;
        unsafe {
            let prev_aa = dc3.GetAntialiasMode();
            dc3.SetAntialiasMode(windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
            let mut i = 0usize;
            while i < q_ref.entries.len() {
                let key = q_ref.entries[i].0;
                let mut end = i + 1;
                while end < q_ref.entries.len() && q_ref.entries[end].0 == key {
                    end += 1;
                }
                q_ref.scratch_rects.clear();
                for (_, _, rc) in &q_ref.entries[i..end] {
                    q_ref.scratch_rects.push(*rc);
                }
                let count = q_ref.scratch_rects.len() as u32;
                batch.Clear();
                if batch
                    .AddSprites(
                        count,
                        q_ref.scratch_rects.as_ptr(),
                        None,
                        None,
                        None,
                        std::mem::size_of::<D2D_RECT_F>() as u32,
                        0,
                        0,
                        0,
                    )
                    .is_ok()
                {
                    dc3.DrawSpriteBatch(
                        batch,
                        0,
                        count,
                        &q_ref.entries[i].1,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        D2D1_SPRITE_OPTIONS_NONE,
                    );
                }
                i = end;
            }
            dc3.SetAntialiasMode(prev_aa);
        }
        q.entries.clear();
    }

    /// Draws an icon using Tier 3 `ID2D1SpriteBatch` when available, falling back cleanly.
    pub fn draw_icon_sprite(&self, bmp: &ID2D1Bitmap, dest: D2D_RECT_F) -> bool {
        let (Some(dc3), Some(batch)) = (self.dc3.as_ref(), self.sprite_batch.as_ref()) else {
            return false;
        };
        unsafe {
            batch.Clear();
            let dest_arr = [dest];
            if batch
                .AddSprites(
                    1,
                    dest_arr.as_ptr(),
                    None,
                    None,
                    None,
                    std::mem::size_of::<D2D_RECT_F>() as u32,
                    0,
                    0,
                    0,
                )
                .is_err()
            {
                return false;
            }
            let prev_aa = dc3.GetAntialiasMode();
            dc3.SetAntialiasMode(windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
            dc3.DrawSpriteBatch(
                batch,
                0,
                1,
                bmp,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                D2D1_SPRITE_OPTIONS_NONE,
            );
            dc3.SetAntialiasMode(prev_aa);
        }
        true
    }
}

// ---- Zero-Allocation GPU Visual Effects Cache (`GpuResourceCache`) ---------------------------

/// Persistent device-dependent GPU effects, gradient brushes, and physical-pixel offscreen
/// layers created once at device initialization (never allocated inside `on_paint`).
#[derive(Default)]
pub struct GpuResourceCache {
    pub blur_effect: Option<ID2D1Effect>,
    pub blur_output: Option<ID2D1Image>,
    pub shadow_effect: Option<ID2D1Effect>,
    pub shadow_output: Option<ID2D1Image>,
    /// Pre-rendered physical-pixel dot bitmap wired once into `shadow_effect` (zero alloc/frame).
    pub peak_dot_bitmap: Option<ID2D1Bitmap>,
    pub shimmer_brush: Option<ID2D1LinearGradientBrush>,
    pub speed_area_brush: Option<ID2D1LinearGradientBrush>,
    pub peak_halo_brush: Option<ID2D1RadialGradientBrush>,
    pub pause_amber_brush: Option<ID2D1SolidColorBrush>,
    pub complete_green_brush: Option<ID2D1SolidColorBrush>,
    /// High-DPI physical-pixel offscreen cached sidebar background layer.
    pub sidebar_layer: Option<OffscreenChromeLayer>,
    /// High-DPI physical-pixel offscreen cached top-bar chrome layer.
    pub topbar_layer: Option<OffscreenChromeLayer>,
    /// High-DPI physical-pixel offscreen cached speed-chart gridlines layer.
    pub chart_grid_layer: Option<OffscreenChromeLayer>,
    /// High-DPI physical-pixel offscreen frosted surface layer wired into `blur_effect` for the console drawer.
    pub console_blur_layer: Option<OffscreenChromeLayer>,
    pub palette_index: usize,
    pub dpi: u32,
    pub effects_enabled: bool,
}

pub struct OffscreenChromeLayer {
    pub bitmap: ID2D1Bitmap,
    pub dip_w: f32,
    pub dip_h: f32,
    pub dpi: u32,
    pub palette_index: usize,
}

impl GpuResourceCache {
    pub fn clear(&mut self) {
        self.blur_effect = None;
        self.blur_output = None;
        self.shadow_effect = None;
        self.shadow_output = None;
        self.peak_dot_bitmap = None;
        self.shimmer_brush = None;
        self.speed_area_brush = None;
        self.peak_halo_brush = None;
        self.pause_amber_brush = None;
        self.complete_green_brush = None;
        self.sidebar_layer = None;
        self.topbar_layer = None;
        self.chart_grid_layer = None;
        self.console_blur_layer = None;
        self.effects_enabled = false;
    }

    pub fn invalidate_offscreen_layers(&mut self) {
        self.sidebar_layer = None;
        self.topbar_layer = None;
        self.chart_grid_layer = None;
        self.console_blur_layer = None;
    }

    /// Rebuilds all cached GPU effects and gradient brushes once per device / palette / DPI.
    pub fn rebuild(
        &mut self,
        target: &ID2D1RenderTarget,
        dc: Option<&ID2D1DeviceContext>,
        palette: &theme::Palette,
        palette_index: usize,
        dpi: u32,
        allow_heavy_effects: bool,
    ) {
        self.clear();
        self.palette_index = palette_index;
        self.dpi = dpi;
        self.effects_enabled = allow_heavy_effects && dc.is_some();

        let accent = palette.colors[theme::ColorToken::Accent as usize];
        let ar = ((accent.rgb >> 16) & 0xFF) as f32 / 255.0;
        let ag = ((accent.rgb >> 8) & 0xFF) as f32 / 255.0;
        let ab = (accent.rgb & 0xFF) as f32 / 255.0;

        unsafe {
            // 1. Progress bar GPU shimmer brush (animated via SetTransform per frame).
            let shimmer_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.0 },
                },
                D2D1_GRADIENT_STOP {
                    position: 0.5,
                    color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.42 },
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.0 },
                },
            ];
            let shimmer_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                endPoint: D2D_POINT_2F { x: 1.0, y: 0.0 },
            };
            self.shimmer_brush = target
                .CreateGradientStopCollection(&shimmer_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .ok()
                .and_then(|sc| target.CreateLinearGradientBrush(&shimmer_props, None, &sc).ok());

            // 2. Speed graph vertical translucent gradient brush.
            let area_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: D2D1_COLOR_F { r: ar, g: ag, b: ab, a: 0.34 },
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: D2D1_COLOR_F { r: ar, g: ag, b: ab, a: 0.03 },
                },
            ];
            let area_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                endPoint: D2D_POINT_2F { x: 0.0, y: 1.0 },
            };
            self.speed_area_brush = target
                .CreateGradientStopCollection(&area_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .ok()
                .and_then(|sc| target.CreateLinearGradientBrush(&area_props, None, &sc).ok());

            // 3. Peak/current sample dot glowing halo brush (Tier 1 & fallback).
            let halo_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: D2D1_COLOR_F { r: ar, g: ag, b: ab, a: 0.65 },
                },
                D2D1_GRADIENT_STOP {
                    position: 0.55,
                    color: D2D1_COLOR_F { r: ar, g: ag, b: ab, a: 0.22 },
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: D2D1_COLOR_F { r: ar, g: ag, b: ab, a: 0.0 },
                },
            ];
            let halo_props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: D2D_POINT_2F { x: 0.0, y: 0.0 },
                gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                radiusX: 11.0,
                radiusY: 11.0,
            };
            self.peak_halo_brush = target
                .CreateGradientStopCollection(&halo_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .ok()
                .and_then(|sc| target.CreateRadialGradientBrush(&halo_props, None, &sc).ok());

            // 4. Progress bar amber pause & green completion glow brushes.
            let amber = D2D1_COLOR_F { r: 0.96, g: 0.65, b: 0.14, a: 0.95 };
            let green = D2D1_COLOR_F { r: 0.18, g: 0.78, b: 0.42, a: 0.95 };
            self.pause_amber_brush = target.CreateSolidColorBrush(&amber, None).ok();
            self.complete_green_brush = target.CreateSolidColorBrush(&green, None).ok();

            // 5. Tier 2+ GPU Effects (disabled automatically on software/WARP/RDP adapters).
            if allow_heavy_effects {
                if let Some(dc) = dc {
                    if let Ok(blur) = dc.CreateEffect(&CLSID_D2D1GaussianBlur) {
                        let sd: f32 = 8.0;
                        let _ = blur.SetValue(
                            D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                            D2D1_PROPERTY_TYPE_FLOAT,
                            std::slice::from_raw_parts(&sd as *const f32 as *const u8, 4),
                        );
                        // D2D1_BORDER_MODE_HARD = 1
                        let bm: u32 = 1;
                        let _ = blur.SetValue(
                            D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                            D2D1_PROPERTY_TYPE_ENUM,
                            std::slice::from_raw_parts(&bm as *const u32 as *const u8, 4),
                        );
                        self.blur_output = blur.GetOutput().ok();
                        self.blur_effect = Some(blur);
                    }
                    if let Ok(shadow) = dc.CreateEffect(&CLSID_D2D1Shadow) {
                        let sd: f32 = 4.5;
                        let _ = shadow.SetValue(
                            D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
                            D2D1_PROPERTY_TYPE_FLOAT,
                            std::slice::from_raw_parts(&sd as *const f32 as *const u8, 4),
                        );
                        let col = [ar, ag, ab, 0.85f32];
                        let _ = shadow.SetValue(
                            D2D1_SHADOW_PROP_COLOR.0 as u32,
                            D2D1_PROPERTY_TYPE_VECTOR4,
                            std::slice::from_raw_parts(col.as_ptr() as *const u8, 16),
                        );
                        // Pre-render a 28x28 DIP physical-pixel dot bitmap once and wire it to
                        // `shadow_effect` so speed-chart peak/current halos execute on the GPU
                        // via `ID2D1DeviceContext::DrawImage` with zero per-frame allocations.
                        if let Some(dot_layer) = Self::build_physical_offscreen_layer(
                            target,
                            28.0,
                            28.0,
                            dpi,
                            palette_index,
                            |off_rt| {
                                let white = D2D1_COLOR_F {
                                    r: 1.0,
                                    g: 1.0,
                                    b: 1.0,
                                    a: 1.0,
                                };
                                if let Ok(br) = off_rt.CreateSolidColorBrush(&white, None) {
                                    off_rt.FillEllipse(
                                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                            point: D2D_POINT_2F { x: 14.0, y: 14.0 },
                                            radiusX: 3.4,
                                            radiusY: 3.4,
                                        },
                                        &br,
                                    );
                                }
                            },
                        ) {
                            shadow.SetInput(0, &dot_layer.bitmap, false);
                            self.peak_dot_bitmap = Some(dot_layer.bitmap);
                            self.shadow_output = shadow.GetOutput().ok();
                        }
                        self.shadow_effect = Some(shadow);
                    }
                }
            }
        }
    }

    /// Creates a high-DPI physical-pixel offscreen bitmap layer (`dip_size * (dpi / 96.0)`)
    /// rendered via `CreateCompatibleRenderTarget` with matching DPI metadata so 125%-200%+
    /// displays remain razor-sharp.
    pub fn build_physical_offscreen_layer<F>(
        target: &ID2D1RenderTarget,
        dip_w: f32,
        dip_h: f32,
        dpi: u32,
        palette_index: usize,
        paint_fn: F,
    ) -> Option<OffscreenChromeLayer>
    where
        F: FnOnce(&ID2D1RenderTarget),
    {
        if dip_w <= 1.0 || dip_h <= 1.0 {
            return None;
        }
        let scale = (dpi.max(96) as f32) / 96.0;
        let px_w = (dip_w * scale).round().max(1.0) as u32;
        let px_h = (dip_h * scale).round().max(1.0) as u32;
        let desired_dip = D2D_SIZE_F {
            width: dip_w,
            height: dip_h,
        };
        let desired_px = D2D_SIZE_U {
            width: px_w,
            height: px_h,
        };
        let fmt = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        unsafe {
            let compat = target
                .CreateCompatibleRenderTarget(
                    Some(&desired_dip),
                    Some(&desired_px),
                    Some(&fmt),
                    windows::Win32::Graphics::Direct2D::D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
                )
                .ok()?;
            let rt: ID2D1RenderTarget = compat.cast().ok()?;
            rt.SetDpi(dpi as f32, dpi as f32);
            rt.BeginDraw();
            let clear = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            rt.Clear(Some(&clear));
            paint_fn(&rt);
            if rt.EndDraw(None, None).is_err() {
                return None;
            }
            let bitmap = compat.GetBitmap().ok()?;
            Some(OffscreenChromeLayer {
                bitmap,
                dip_w,
                dip_h,
                dpi,
                palette_index,
            })
        }
    }
}

// ---- Bounded DirectWrite `IDWriteTextLayout` Cache (~512 entries) ----------------------------

const TEXT_LAYOUT_CACHE_MAX: usize = 512;

#[derive(Hash, PartialEq, Eq)]
pub struct TextLayoutKey {
    pub text: String,
    pub role: u8,
    pub align: u8,
    pub ellipsis: bool,
    pub tabular: bool,
    pub max_w_q: i32,
    pub max_h_q: i32,
}

#[derive(Default)]
pub struct TextLayoutCache {
    map: HashMap<TextLayoutKey, IDWriteTextLayout>,
}

impl TextLayoutCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::with_capacity(128),
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&self, key: &TextLayoutKey) -> Option<IDWriteTextLayout> {
        self.map.get(key).cloned()
    }

    pub fn insert(&mut self, key: TextLayoutKey, layout: IDWriteTextLayout) {
        if self.map.len() >= TEXT_LAYOUT_CACHE_MAX {
            self.map.clear();
        }
        self.map.insert(key, layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_and_remote_adapter_guard_detects_all_cases() {
        assert!(!classify_software_or_remote(0x10DE, 0x2684, 0, false)); // Real NVIDIA GPU
        assert!(classify_software_or_remote(
            0x1414,
            0x008C,
            0,
            false
        )); // Microsoft Basic Render Driver
        assert!(classify_software_or_remote(
            0x10DE,
            0x2684,
            DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            false
        )); // DXGI_ADAPTER_FLAG_SOFTWARE
        assert!(classify_software_or_remote(0x10DE, 0x2684, 0, true)); // Remote Desktop
    }

    #[test]
    fn double_buffer_dirty_rect_union_merges_and_clamps() {
        let a = RECT {
            left: -10,
            top: 20,
            right: 120,
            bottom: 80,
        };
        let b = RECT {
            left: 100,
            top: 50,
            right: 500,
            bottom: 400,
        };
        let u = union_dirty_rects(Some(a), Some(b), 300, 200).expect("valid union");
        assert_eq!(u.left, 0);
        assert_eq!(u.top, 20);
        assert_eq!(u.right, 300);
        assert_eq!(u.bottom, 200);
        assert!(union_dirty_rects(None, None, 300, 200).is_none());
    }

    #[test]
    fn full_frame_after_partial_never_clips_to_prev_dirty_rect() {
        let hover = RECT {
            left: 10,
            top: 20,
            right: 120,
            bottom: 60,
        };
        // Full frame requested after a partial hover frame MUST NOT clip to `hover`.
        assert!(union_dirty_rects(Some(hover), None, 800, 600).is_none());
        // Partial hover frame right after a full frame MUST also repaint full so both
        // swapchain buffers stay in sync.
        assert!(union_dirty_rects(None, Some(hover), 800, 600).is_none());
    }

    #[test]
    fn windows_build_query_succeeds_on_windows() {
        let build = query_windows_build();
        assert!(build >= 7600, "expected Windows 7+ build number, got {build}");
    }

    #[test]
    fn tier23_shared_factory_draws_stroke_and_path_without_wrong_factory() {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
            D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_STROKE_STYLE_PROPERTIES,
        };

        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .expect("D2D1CreateFactory");
        let Ok(factory1) = factory.cast::<ID2D1Factory1>() else {
            return; // Unpatched Win7 SP1 without KB2670838
        };
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
            D3D_FEATURE_LEVEL_9_3,
        ];
        let Ok((d3d_device, _, _)) = (unsafe {
            crate::platform::gpu_compute::dynamic_d3d11_create_device(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                &feature_levels,
            )
        }) else {
            return; // Headless CI without hardware D3D11
        };
        let dxgi_device: IDXGIDevice = d3d_device.cast().expect("IDXGIDevice");
        let d2d_device = unsafe { factory1.CreateDevice(&dxgi_device) }
            .expect("ID2D1Factory1::CreateDevice");
        let dc = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .expect("CreateDeviceContext");
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let target_bmp = unsafe {
            dc.CreateBitmap(D2D_SIZE_U { width: 64, height: 64 }, None, 0, &props)
        }
        .expect("CreateBitmap");
        unsafe { dc.SetTarget(&target_bmp) };

        // Resources created from `factory` (like Renderer::round_stroke & PathGeometry) MUST draw
        // onto `dc` without triggering D2DERR_WRONG_FACTORY (0x88990012).
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let stroke = unsafe { factory.CreateStrokeStyle(&stroke_props, None) }
            .expect("CreateStrokeStyle");
        let path = unsafe { factory.CreatePathGeometry() }.expect("CreatePathGeometry");
        let sink = unsafe { path.Open() }.expect("path.Open");
        unsafe {
            sink.BeginFigure(D2D_POINT_2F { x: 4.0, y: 4.0 }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLine(D2D_POINT_2F { x: 60.0, y: 60.0 });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().expect("sink.Close");
        }
        let rt: ID2D1RenderTarget = dc.cast().expect("ID2D1RenderTarget");
        let brush = unsafe {
            rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )
        }
        .expect("CreateSolidColorBrush");

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            rt.DrawGeometry(&path, &brush, 2.0, Some(&stroke));
            rt.EndDraw(None, None)
                .expect("EndDraw must succeed without D2DERR_WRONG_FACTORY");
        }
    }
}


fn system_transparency_enabled() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value = 1u32;
    let mut size = 4u32;
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"), RRF_RT_REG_DWORD, None,
            Some((&mut value as *mut u32).cast()), Some(&mut size))
    };
    result.0 != 0 || value != 0
}
