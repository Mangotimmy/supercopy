//! Optional dynamically-loaded Live2D Cubism Core (`.model3.json` / `.moc3`) renderer.
//!
//! Preserves SuperCopy's single-exe offline invariant (AGENTS.md #4 & #9):
//! - NEVER statically links `Live2DCubismCore.dll`.
//! - Resolves `Live2DCubismCore.dll` at runtime via `LoadLibraryW` + `GetProcAddress` from:
//!   1. Next to `SuperCopy.exe` (`<exe_dir>\Live2DCubismCore.dll`)
//!   2. `%LOCALAPPDATA%\SuperCopy\live2d\Live2DCubismCore.dll`
//! - When present, loads any standard `.model3.json` + `.moc3` + PNG textures, drives standard
//!   Live2D parameters (`ParamAngleX/Y`, `ParamBodyAngleX`, `ParamEyeLOpen/ROpen`,
//!   `ParamEyeBallX/Y`, `ParamBreath`, `ParamMouthOpenY`), and rasterizes sorted textured
//!   triangles into a reusable `PBGRA32` `ID2D1Bitmap` so the model renders seamlessly through
//!   SuperCopy's animated Liquid Glass compositor in GPU, Hybrid, and CPU-Only modes.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICFormatConverter,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::ui::puppet::PuppetFrameInput;
use crate::ui::theme;

const CSM_ALIGN_OF_MOC: usize = 64;
const CSM_ALIGN_OF_MODEL: usize = 16;
const CSM_IS_VISIBLE_FLAG: u8 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct CsmVector2 {
    x: f32,
    y: f32,
}

type FnGetVersion = unsafe extern "C" fn() -> u32;
type FnReviveMocInPlace = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;
type FnGetSizeofModel = unsafe extern "C" fn(*const c_void) -> u32;
type FnInitializeModelInPlace =
    unsafe extern "C" fn(*const c_void, *mut c_void, u32) -> *mut c_void;
type FnReadCanvasInfo =
    unsafe extern "C" fn(*const c_void, *mut CsmVector2, *mut CsmVector2, *mut f32);
type FnGetParameterCount = unsafe extern "C" fn(*const c_void) -> i32;
type FnGetParameterIds = unsafe extern "C" fn(*const c_void) -> *const *const c_char;
type FnGetParameterValues = unsafe extern "C" fn(*mut c_void) -> *mut f32;
type FnGetParameterDefaultValues = unsafe extern "C" fn(*const c_void) -> *const f32;
type FnGetDrawableCount = unsafe extern "C" fn(*const c_void) -> i32;
type FnGetDrawableTextureIndices = unsafe extern "C" fn(*const c_void) -> *const i32;
type FnGetDrawableVertexCounts = unsafe extern "C" fn(*const c_void) -> *const i32;
type FnGetDrawableVertexPositions =
    unsafe extern "C" fn(*const c_void) -> *const *const CsmVector2;
type FnGetDrawableVertexUvs = unsafe extern "C" fn(*const c_void) -> *const *const CsmVector2;
type FnGetDrawableIndexCounts = unsafe extern "C" fn(*const c_void) -> *const i32;
type FnGetDrawableIndices = unsafe extern "C" fn(*const c_void) -> *const *const u16;
type FnGetDrawableOpacities = unsafe extern "C" fn(*const c_void) -> *const f32;
type FnGetDrawableRenderOrders = unsafe extern "C" fn(*const c_void) -> *const i32;
type FnGetDrawableDynamicFlags = unsafe extern "C" fn(*const c_void) -> *const u8;
type FnUpdateModel = unsafe extern "C" fn(*mut c_void);

struct CubismCoreApi {
    _module: HMODULE,
    get_version: FnGetVersion,
    revive_moc_in_place: FnReviveMocInPlace,
    get_sizeof_model: FnGetSizeofModel,
    initialize_model_in_place: FnInitializeModelInPlace,
    read_canvas_info: FnReadCanvasInfo,
    get_parameter_count: FnGetParameterCount,
    get_parameter_ids: FnGetParameterIds,
    get_parameter_values: FnGetParameterValues,
    get_parameter_default_values: FnGetParameterDefaultValues,
    get_drawable_count: FnGetDrawableCount,
    get_drawable_texture_indices: FnGetDrawableTextureIndices,
    get_drawable_vertex_counts: FnGetDrawableVertexCounts,
    get_drawable_vertex_positions: FnGetDrawableVertexPositions,
    get_drawable_vertex_uvs: FnGetDrawableVertexUvs,
    get_drawable_index_counts: FnGetDrawableIndexCounts,
    get_drawable_indices: FnGetDrawableIndices,
    get_drawable_opacities: FnGetDrawableOpacities,
    get_drawable_render_orders: FnGetDrawableRenderOrders,
    get_drawable_dynamic_flags: FnGetDrawableDynamicFlags,
    update_model: FnUpdateModel,
}

// SAFETY: Cubism Core function pointers are immutable process-wide exports.
unsafe impl Send for CubismCoreApi {}
unsafe impl Sync for CubismCoreApi {}

static CUBISM_API: OnceLock<Option<CubismCoreApi>> = OnceLock::new();

/// Candidate search paths for `Live2DCubismCore.dll`.
pub fn cubism_dll_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("Live2DCubismCore.dll"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        paths.push(
            PathBuf::from(local)
                .join("SuperCopy")
                .join("live2d")
                .join("Live2DCubismCore.dll"),
        );
    }
    paths
}

/// Returns `true` if `Live2DCubismCore.dll` was dynamically loaded and all Core symbols resolved.
pub fn is_cubism_core_available() -> bool {
    cubism_api().is_some()
}

fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Option<T> {
    unsafe {
        let proc = GetProcAddress(module, PCSTR(name.as_ptr()))?;
        Some(std::mem::transmute_copy(&proc))
    }
}

fn cubism_api() -> Option<&'static CubismCoreApi> {
    CUBISM_API
        .get_or_init(|| {
            for candidate in cubism_dll_search_paths() {
                if !candidate.is_file() {
                    continue;
                }
                let wide: Vec<u16> = candidate
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let Ok(module) = (unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }) else {
                    continue;
                };
                if module.is_invalid() {
                    continue;
                }
                let api = CubismCoreApi {
                    _module: module,
                    get_version: load_sym(module, b"csmGetVersion\0")?,
                    revive_moc_in_place: load_sym(module, b"csmReviveMocInPlace\0")?,
                    get_sizeof_model: load_sym(module, b"csmGetSizeofModel\0")?,
                    initialize_model_in_place: load_sym(module, b"csmInitializeModelInPlace\0")?,
                    read_canvas_info: load_sym(module, b"csmReadCanvasInfo\0")?,
                    get_parameter_count: load_sym(module, b"csmGetParameterCount\0")?,
                    get_parameter_ids: load_sym(module, b"csmGetParameterIds\0")?,
                    get_parameter_values: load_sym(module, b"csmGetParameterValues\0")?,
                    get_parameter_default_values: load_sym(
                        module,
                        b"csmGetParameterDefaultValues\0",
                    )?,
                    get_drawable_count: load_sym(module, b"csmGetDrawableCount\0")?,
                    get_drawable_texture_indices: load_sym(
                        module,
                        b"csmGetDrawableTextureIndices\0",
                    )?,
                    get_drawable_vertex_counts: load_sym(module, b"csmGetDrawableVertexCounts\0")?,
                    get_drawable_vertex_positions: load_sym(
                        module,
                        b"csmGetDrawableVertexPositions\0",
                    )?,
                    get_drawable_vertex_uvs: load_sym(module, b"csmGetDrawableVertexUvs\0")?,
                    get_drawable_index_counts: load_sym(module, b"csmGetDrawableIndexCounts\0")?,
                    get_drawable_indices: load_sym(module, b"csmGetDrawableIndices\0")?,
                    get_drawable_opacities: load_sym(module, b"csmGetDrawableOpacities\0")?,
                    get_drawable_render_orders: load_sym(module, b"csmGetDrawableRenderOrders\0")?,
                    get_drawable_dynamic_flags: load_sym(module, b"csmGetDrawableDynamicFlags\0")?,
                    update_model: load_sym(module, b"csmUpdateModel\0")?,
                };
                let ver = unsafe { (api.get_version)() };
                crate::platform::console::log_event(
                    "LIVE2D",
                    &format!(
                        "Loaded Live2DCubismCore.dll v{}.{}.{} from {}",
                        (ver >> 24) & 0xFF,
                        (ver >> 16) & 0xFF,
                        ver & 0xFFFF,
                        candidate.display()
                    ),
                );
                return Some(api);
            }
            None
        })
        .as_ref()
}

/// Parsed references from a standard Live2D `.model3.json` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model3Spec {
    pub moc_rel_path: String,
    pub texture_rel_paths: Vec<String>,
}

/// Hand-written `.model3.json` parser extracting `FileReferences.Moc` and `FileReferences.Textures`.
pub fn parse_model3_json(json: &str) -> Result<Model3Spec, String> {
    let moc_rel_path = extract_json_string(json, "Moc")
        .ok_or_else(|| "model3.json is missing FileReferences.Moc".to_string())?;
    let texture_rel_paths = extract_json_string_array(json, "Textures");
    if texture_rel_paths.is_empty() {
        return Err("model3.json is missing FileReferences.Textures".to_string());
    }
    Ok(Model3Spec {
        moc_rel_path,
        texture_rel_paths,
    })
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = json.find(&pat)?;
    let rest = &json[pos + pat.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    parse_quoted_str(&after[1..]).map(|(s, _)| s)
}

fn extract_json_string_array(json: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{key}\"");
    let Some(pos) = json.find(&pat) else {
        return Vec::new();
    };
    let rest = &json[pos + pat.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let mut slice = &rest[open + 1..];
    let mut out = Vec::new();
    while !slice.is_empty() {
        let trimmed = slice.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if trimmed.starts_with(']') || trimmed.is_empty() {
            break;
        }
        if let Some(inner) = trimmed.strip_prefix('"') {
            if let Some((val, rem)) = parse_quoted_str(inner) {
                out.push(val);
                slice = rem;
                continue;
            }
        }
        break;
    }
    out
}

fn parse_quoted_str(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut iter = s.char_indices();
    while let Some((idx, ch)) = iter.next() {
        if ch == '"' {
            return Some((out, &s[idx + 1..]));
        }
        if ch == '\\' {
            if let Some((_, esc)) = iter.next() {
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
        } else {
            out.push(ch);
        }
    }
    None
}

struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl AlignedBuf {
    fn new(size: usize, align: usize) -> Result<Self, String> {
        let aligned_size = size.max(align);
        let layout = Layout::from_size_align(aligned_size, align)
            .map_err(|_| "Invalid Cubism alignment layout".to_string())?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("Out of memory allocating Cubism buffer".to_string());
        }
        Ok(Self { ptr, layout })
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { dealloc(self.ptr, self.layout) };
        }
    }
}

struct TextureRgba {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

fn decode_texture_file_pbgra(path: &Path) -> Result<TextureRgba, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read texture {}: {e}", path.display()))?;
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory failed: {e}"))?;
        let stream = factory.CreateStream().map_err(|e| format!("{e}"))?;
        stream.InitializeFromMemory(&bytes).map_err(|e| format!("{e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("{e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("{e}"))?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).map_err(|e| format!("{e}"))?;
        let converter: IWICFormatConverter =
            factory.CreateFormatConverter().map_err(|e| format!("{e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("{e}"))?;
        let stride = (w as usize) * 4;
        let mut bgra = vec![0u8; stride * (h as usize)];
        converter
            .CopyPixels(std::ptr::null(), stride as u32, &mut bgra)
            .map_err(|e| format!("{e}"))?;
        Ok(TextureRgba {
            w: w as usize,
            h: h as usize,
            bgra,
        })
    }
}

/// Active loaded Live2D Cubism `.moc3` model instance with reusable software framebuffer & D2D bitmap.
pub struct CubismRuntime {
    pub loaded_path: Option<PathBuf>,
    pub last_error: Option<String>,
    _moc_buf: Option<AlignedBuf>,
    _model_buf: Option<AlignedBuf>,
    model_ptr: *mut c_void,
    canvas_w: f32,
    canvas_h: f32,
    origin_x: f32,
    origin_y: f32,
    ppu: f32,
    textures: Vec<TextureRgba>,
    param_indices: ParamIndices,
    fb_w: u32,
    fb_h: u32,
    fb_pixels: Vec<u8>,
    d2d_bmp: Option<ID2D1Bitmap>,
}

#[derive(Default)]
struct ParamIndices {
    angle_x: Option<usize>,
    angle_y: Option<usize>,
    body_x: Option<usize>,
    eye_l: Option<usize>,
    eye_r: Option<usize>,
    ball_x: Option<usize>,
    ball_y: Option<usize>,
    breath: Option<usize>,
    mouth_open: Option<usize>,
}

impl Default for CubismRuntime {
    fn default() -> Self {
        Self {
            loaded_path: None,
            last_error: None,
            _moc_buf: None,
            _model_buf: None,
            model_ptr: std::ptr::null_mut(),
            canvas_w: 1.0,
            canvas_h: 1.0,
            origin_x: 0.5,
            origin_y: 0.5,
            ppu: 1.0,
            textures: Vec::new(),
            param_indices: ParamIndices::default(),
            fb_w: 512,
            fb_h: 640,
            fb_pixels: Vec::new(),
            d2d_bmp: None,
        }
    }
}

impl CubismRuntime {
    pub fn clear_device_resources(&mut self) {
        self.d2d_bmp = None;
    }

    pub fn ensure_loaded(&mut self, model3_path: &Path) -> bool {
        if self.loaded_path.as_deref() == Some(model3_path) && !self.model_ptr.is_null() {
            return true;
        }
        if self.loaded_path.as_deref() == Some(model3_path) && self.last_error.is_some() {
            return false;
        }
        self.loaded_path = Some(model3_path.to_path_buf());
        self.last_error = None;
        self.model_ptr = std::ptr::null_mut();
        self._model_buf = None;
        self._moc_buf = None;
        self.textures.clear();
        self.d2d_bmp = None;

        match self.load_inner(model3_path) {
            Ok(()) => true,
            Err(err) => {
                crate::platform::console::log_event("LIVE2D", &err);
                self.last_error = Some(err);
                false
            }
        }
    }

    fn load_inner(&mut self, model3_path: &Path) -> Result<(), String> {
        let Some(api) = cubism_api() else {
            return Err("Live2DCubismCore.dll not found next to SuperCopy.exe or in %LOCALAPPDATA%\\SuperCopy\\live2d\\".to_string());
        };
        let json = std::fs::read_to_string(model3_path)
            .map_err(|e| format!("Failed reading {}: {e}", model3_path.display()))?;
        let spec = parse_model3_json(&json)?;
        let base_dir = model3_path.parent().unwrap_or_else(|| Path::new("."));
        let moc_bytes = std::fs::read(base_dir.join(&spec.moc_rel_path))
            .map_err(|e| format!("Failed reading .moc3: {e}"))?;

        let moc_buf = AlignedBuf::new(moc_bytes.len(), CSM_ALIGN_OF_MOC)?;
        unsafe {
            std::ptr::copy_nonoverlapping(moc_bytes.as_ptr(), moc_buf.ptr, moc_bytes.len());
        }
        let moc_ptr = unsafe {
            (api.revive_moc_in_place)(moc_buf.ptr as *mut c_void, moc_bytes.len() as u32)
        };
        if moc_ptr.is_null() {
            return Err("csmReviveMocInPlace failed (unsupported or corrupt .moc3)".to_string());
        }

        let model_size = unsafe { (api.get_sizeof_model)(moc_ptr) } as usize;
        if model_size == 0 {
            return Err("csmGetSizeofModel returned 0".to_string());
        }
        let model_buf = AlignedBuf::new(model_size, CSM_ALIGN_OF_MODEL)?;
        let model_ptr = unsafe {
            (api.initialize_model_in_place)(
                moc_ptr,
                model_buf.ptr as *mut c_void,
                model_size as u32,
            )
        };
        if model_ptr.is_null() {
            return Err("csmInitializeModelInPlace failed".to_string());
        }

        let mut size_px = CsmVector2 { x: 1000.0, y: 1000.0 };
        let mut origin_px = CsmVector2 { x: 500.0, y: 500.0 };
        let mut ppu = 500.0f32;
        unsafe { (api.read_canvas_info)(model_ptr, &mut size_px, &mut origin_px, &mut ppu) };

        let mut textures = Vec::with_capacity(spec.texture_rel_paths.len());
        for rel in &spec.texture_rel_paths {
            textures.push(decode_texture_file_pbgra(&base_dir.join(rel))?);
        }

        // Index standard Cubism parameter IDs once
        let mut idx = ParamIndices::default();
        let pcount = unsafe { (api.get_parameter_count)(model_ptr) }.max(0) as usize;
        let pids = unsafe { (api.get_parameter_ids)(model_ptr) };
        if !pids.is_null() {
            for i in 0..pcount {
                let cptr = unsafe { *pids.add(i) };
                if cptr.is_null() {
                    continue;
                }
                if let Ok(name) = unsafe { CStr::from_ptr(cptr) }.to_str() {
                    match name {
                        "ParamAngleX" | "PARAM_ANGLE_X" => idx.angle_x = Some(i),
                        "ParamAngleY" | "PARAM_ANGLE_Y" => idx.angle_y = Some(i),
                        "ParamBodyAngleX" | "PARAM_BODY_ANGLE_X" => idx.body_x = Some(i),
                        "ParamEyeLOpen" | "PARAM_EYE_L_OPEN" => idx.eye_l = Some(i),
                        "ParamEyeROpen" | "PARAM_EYE_R_OPEN" => idx.eye_r = Some(i),
                        "ParamEyeBallX" | "PARAM_EYE_BALL_X" => idx.ball_x = Some(i),
                        "ParamEyeBallY" | "PARAM_EYE_BALL_Y" => idx.ball_y = Some(i),
                        "ParamBreath" | "PARAM_BREATH" => idx.breath = Some(i),
                        "ParamMouthOpenY" | "PARAM_MOUTH_OPEN_Y" => idx.mouth_open = Some(i),
                        _ => {}
                    }
                }
            }
        }

        self._moc_buf = Some(moc_buf);
        self._model_buf = Some(model_buf);
        self.model_ptr = model_ptr;
        self.canvas_w = size_px.x.max(1.0);
        self.canvas_h = size_px.y.max(1.0);
        self.origin_x = origin_px.x;
        self.origin_y = origin_px.y;
        self.ppu = ppu.max(1.0);
        self.textures = textures;
        self.param_indices = idx;
        Ok(())
    }

    /// Updates Live2D parameters, rasterizes the model into `d2d_bmp`, and draws it onto `target`.
    pub fn draw_on_target(
        &mut self,
        target: &ID2D1RenderTarget,
        client: D2D_RECT_F,
        inp: PuppetFrameInput,
    ) -> bool {
        let Some(api) = cubism_api() else {
            return false;
        };
        if self.model_ptr.is_null() || self.textures.is_empty() {
            return false;
        }

        // 1. Update Live2D parameters from phase, cursor, transfer/complete state
        let pcount = unsafe { (api.get_parameter_count)(self.model_ptr) }.max(0) as usize;
        let pvals = unsafe { (api.get_parameter_values)(self.model_ptr) };
        let pdefs = unsafe { (api.get_parameter_default_values)(self.model_ptr) };
        if !pvals.is_null() && !pdefs.is_null() {
            unsafe { std::ptr::copy_nonoverlapping(pdefs, pvals, pcount) };
            let m = crate::ui::puppet::evaluate_motion(inp);
            let set_p = |opt: Option<usize>, val: f32| {
                if let Some(i) = opt {
                    if i < pcount {
                        unsafe { *pvals.add(i) = val };
                    }
                }
            };
            set_p(self.param_indices.angle_x, inp.cursor_x.clamp(-1.0, 1.0) * 24.0 + m.head_rot_deg * 3.0);
            set_p(self.param_indices.angle_y, -inp.cursor_y.clamp(-1.0, 1.0) * 18.0);
            set_p(self.param_indices.body_x, m.body_rot_deg * 6.0);
            let eye_open = (1.0 - m.blink_alpha).clamp(0.0, 1.0);
            set_p(self.param_indices.eye_l, eye_open);
            set_p(self.param_indices.eye_r, eye_open);
            set_p(self.param_indices.ball_x, inp.cursor_x.clamp(-1.0, 1.0) * 0.85);
            set_p(self.param_indices.ball_y, -inp.cursor_y.clamp(-1.0, 1.0) * 0.85);
            set_p(self.param_indices.breath, ((inp.phase_sec * 1.95).sin() * 0.5 + 0.5).clamp(0.0, 1.0));
            set_p(self.param_indices.mouth_open, m.mouth_active_alpha * 0.65);
        }
        unsafe { (api.update_model)(self.model_ptr) };

        // 2. Software-rasterize sorted drawables into `fb_pixels` (512x640 PBGRA32)
        let fw = self.fb_w as usize;
        let fh = self.fb_h as usize;
        if self.fb_pixels.len() != fw * fh * 4 {
            self.fb_pixels.resize(fw * fh * 4, 0);
        } else {
            self.fb_pixels.fill(0);
        }

        let dcount = unsafe { (api.get_drawable_count)(self.model_ptr) }.max(0) as usize;
        let tex_ids = unsafe { (api.get_drawable_texture_indices)(self.model_ptr) };
        let v_counts = unsafe { (api.get_drawable_vertex_counts)(self.model_ptr) };
        let v_pos = unsafe { (api.get_drawable_vertex_positions)(self.model_ptr) };
        let v_uvs = unsafe { (api.get_drawable_vertex_uvs)(self.model_ptr) };
        let i_counts = unsafe { (api.get_drawable_index_counts)(self.model_ptr) };
        let indices = unsafe { (api.get_drawable_indices)(self.model_ptr) };
        let opacities = unsafe { (api.get_drawable_opacities)(self.model_ptr) };
        let orders = unsafe { (api.get_drawable_render_orders)(self.model_ptr) };
        let dflags = unsafe { (api.get_drawable_dynamic_flags)(self.model_ptr) };

        let mut draw_order: Vec<(i32, usize)> = (0..dcount)
            .map(|i| (unsafe { *orders.add(i) }, i))
            .collect();
        draw_order.sort_by_key(|&(ord, _)| ord);

        let scale_to_fb = (fw as f32 / self.canvas_w).min(fh as f32 / self.canvas_h);
        let fb_ox = (fw as f32 - self.canvas_w * scale_to_fb) * 0.5 + self.origin_x * scale_to_fb;
        let fb_oy = (fh as f32 - self.canvas_h * scale_to_fb) * 0.5
            + (self.canvas_h - self.origin_y) * scale_to_fb;

        for &(_, di) in &draw_order {
            let flag = unsafe { *dflags.add(di) };
            let opacity = unsafe { *opacities.add(di) };
            if (flag & CSM_IS_VISIBLE_FLAG) == 0 || opacity <= 0.01 {
                continue;
            }
            let tid = unsafe { *tex_ids.add(di) };
            if tid < 0 || (tid as usize) >= self.textures.len() {
                continue;
            }
            let tex = &self.textures[tid as usize];
            let vc = unsafe { *v_counts.add(di) }.max(0) as usize;
            let ic = unsafe { *i_counts.add(di) }.max(0) as usize;
            if vc == 0 || ic < 3 {
                continue;
            }
            let vp = unsafe { *v_pos.add(di) };
            let vu = unsafe { *v_uvs.add(di) };
            let ip = unsafe { *indices.add(di) };
            if vp.is_null() || vu.is_null() || ip.is_null() {
                continue;
            }
            let mut t = 0usize;
            while t + 2 < ic {
                let i0 = unsafe { *ip.add(t) } as usize;
                let i1 = unsafe { *ip.add(t + 1) } as usize;
                let i2 = unsafe { *ip.add(t + 2) } as usize;
                t += 3;
                if i0 >= vc || i1 >= vc || i2 >= vc {
                    continue;
                }
                let p0 = unsafe { *vp.add(i0) };
                let p1 = unsafe { *vp.add(i1) };
                let p2 = unsafe { *vp.add(i2) };
                let u0 = unsafe { *vu.add(i0) };
                let u1 = unsafe { *vu.add(i1) };
                let u2 = unsafe { *vu.add(i2) };

                let x0 = fb_ox + p0.x * self.ppu * scale_to_fb;
                let y0 = fb_oy - p0.y * self.ppu * scale_to_fb;
                let x1 = fb_ox + p1.x * self.ppu * scale_to_fb;
                let y1 = fb_oy - p1.y * self.ppu * scale_to_fb;
                let x2 = fb_ox + p2.x * self.ppu * scale_to_fb;
                let y2 = fb_oy - p2.y * self.ppu * scale_to_fb;

                rasterize_tri_pbgra(
                    &mut self.fb_pixels,
                    fw,
                    fh,
                    tex,
                    opacity,
                    (x0, y0, u0.x, 1.0 - u0.y),
                    (x1, y1, u1.x, 1.0 - u1.y),
                    (x2, y2, u2.x, 1.0 - u2.y),
                );
            }
        }

        // 3. Upload `fb_pixels` into cached `ID2D1Bitmap` and draw right-aligned onto `target`
        if self.d2d_bmp.is_none() {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            self.d2d_bmp = unsafe {
                target.CreateBitmap(
                    D2D_SIZE_U {
                        width: self.fb_w,
                        height: self.fb_h,
                    },
                    Some(self.fb_pixels.as_ptr() as *const c_void),
                    self.fb_w * 4,
                    &props,
                )
            }
            .ok();
        } else if let Some(bmp) = self.d2d_bmp.as_ref() {
            let _ = unsafe {
                bmp.CopyFromMemory(None, self.fb_pixels.as_ptr() as *const c_void, self.fb_w * 4)
            };
        }

        let Some(bmp) = self.d2d_bmp.as_ref() else {
            return false;
        };
        let width = theme::width(client);
        let height = theme::height(client);
        let char_h = (height * 1.02).max(320.0);
        let char_w = char_h * (self.fb_w as f32 / self.fb_h as f32);
        let left = (client.left + width * 0.72 - char_w * 0.5)
            .min(client.right - char_w * 0.92)
            .max(client.left + (width - char_w) * 0.5);
        let dest = theme::rect(left, client.bottom - char_h, left + char_w, client.bottom);
        unsafe {
            target.DrawBitmap(
                bmp,
                Some(&dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_tri_pbgra(
    fb: &mut [u8],
    fw: usize,
    fh: usize,
    tex: &TextureRgba,
    opacity: f32,
    v0: (f32, f32, f32, f32),
    v1: (f32, f32, f32, f32),
    v2: (f32, f32, f32, f32),
) {
    let min_x = v0.0.min(v1.0).min(v2.0).floor().max(0.0) as usize;
    let max_x = v0.0.max(v1.0).max(v2.0).ceil().min((fw - 1) as f32) as usize;
    let min_y = v0.1.min(v1.1).min(v2.1).floor().max(0.0) as usize;
    let max_y = v0.1.max(v1.1).max(v2.1).ceil().min((fh - 1) as f32) as usize;
    let denom = (v1.1 - v2.1) * (v0.0 - v2.0) + (v2.0 - v1.0) * (v0.1 - v2.1);
    if denom.abs() < 1e-4 {
        return;
    }
    let inv_d = 1.0 / denom;
    let tw = (tex.w - 1) as f32;
    let th = (tex.h - 1) as f32;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let w0 = ((v1.1 - v2.1) * (px - v2.0) + (v2.0 - v1.0) * (py - v2.1)) * inv_d;
            let w1 = ((v2.1 - v0.1) * (px - v2.0) + (v0.0 - v2.0) * (py - v2.1)) * inv_d;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let u = (w0 * v0.2 + w1 * v1.2 + w2 * v2.2).clamp(0.0, 1.0);
            let v = (w0 * v0.3 + w1 * v1.3 + w2 * v2.3).clamp(0.0, 1.0);
            let tx = (u * tw) as usize;
            let ty = (v * th) as usize;
            let ti = (ty * tex.w + tx) * 4;
            let sa = (tex.bgra[ti + 3] as f32 / 255.0) * opacity;
            if sa <= 0.004 {
                continue;
            }
            let di = (y * fw + x) * 4;
            let inv_sa = 1.0 - sa;
            let sb = tex.bgra[ti] as f32 * opacity;
            let sg = tex.bgra[ti + 1] as f32 * opacity;
            let sr = tex.bgra[ti + 2] as f32 * opacity;
            fb[di] = (sb + fb[di] as f32 * inv_sa).clamp(0.0, 255.0) as u8;
            fb[di + 1] = (sg + fb[di + 1] as f32 * inv_sa).clamp(0.0, 255.0) as u8;
            fb[di + 2] = (sr + fb[di + 2] as f32 * inv_sa).clamp(0.0, 255.0) as u8;
            fb[di + 3] = ((sa * 255.0) + fb[di + 3] as f32 * inv_sa).clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model3_json_parser_extracts_moc_and_textures() {
        let sample = r#"{
            "Version": 3,
            "FileReferences": {
                "Moc": "hiyori_pro_t11.moc3",
                "Textures": [
                    "hiyori_pro_t11.2048/texture_00.png",
                    "hiyori_pro_t11.2048/texture_01.png"
                ]
            }
        }"#;
        let spec = parse_model3_json(sample).expect("parse model3.json");
        assert_eq!(spec.moc_rel_path, "hiyori_pro_t11.moc3");
        assert_eq!(
            spec.texture_rel_paths,
            vec![
                "hiyori_pro_t11.2048/texture_00.png",
                "hiyori_pro_t11.2048/texture_01.png",
            ]
        );
    }

    #[test]
    fn aligned_buffer_respects_cubism_64_byte_alignment() {
        let buf = AlignedBuf::new(128, CSM_ALIGN_OF_MOC).expect("aligned alloc");
        assert_eq!((buf.ptr as usize) % CSM_ALIGN_OF_MOC, 0);
    }

    #[test]
    fn missing_cubism_dll_fails_gracefully_with_actionable_error() {
        let mut rt = CubismRuntime::default();
        let ok = rt.ensure_loaded(Path::new("nonexistent.model3.json"));
        assert!(!ok);
        assert!(rt.last_error.is_some());
    }
}
