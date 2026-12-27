//! Live2D-style multi-layer Direct2D anime puppet engine.
//!
//! Each character is stored offline inside `assets/puppets.scpak` (`SCPUP001` container) as
//! 9 aligned assets:
//!   0: `backdrop`    (16:9 dark-mode ambient JPEG)
//!   1: `hair_back`   (transparent RGBA PNG — phase-lagged secondary sway)
//!   2: `body`        (transparent RGBA PNG — chest breathing scale + subtle sway)
//!   3: `head`        (transparent RGBA PNG — neck-pivoted head tilt + cursor look)
//!   4: `eyes_open`   (transparent RGBA PNG — cursor gaze offset)
//!   5: `eyes_closed` (transparent RGBA PNG — smooth single & double blink crossfade)
//!   6: `mouth_idle`  (transparent RGBA PNG — calm smile)
//!   7: `mouth_active`(transparent RGBA PNG — cheerful/celebratory smile during transfer/complete)
//!   8: `hair_front`  (transparent RGBA PNG — forehead-pivoted bangs sway + depth parallax)
//!
//! Decoding uses Windows WIC directly from memory (`IWICStream::InitializeFromMemory`), working
//! offline on Windows 7 SP1 through Windows 11 in GPU, Hybrid, and CPU-Only modes.

use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICFormatConverter,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::ui::background::{self, PRESET_SUPERCOPY_GIRL_LIVE};
use crate::ui::theme;

pub const PRESET_PUPPET_SAKURA: &str = "preset:puppet_sakura";
pub const PRESET_PUPPET_AQUA: &str = "preset:puppet_aqua";
pub const PRESET_PUPPET_VIOLET: &str = "preset:puppet_violet";
pub const PRESET_PUPPET_EMBER: &str = "preset:puppet_ember";

pub const PUPPET_COUNT: usize = 5;
pub const PUPPET_LAYER_COUNT: usize = 9;

const PACK_MAGIC: &[u8; 8] = b"SCPUP001";
const PUPPET_PACK_BYTES: &[u8] = include_bytes!("../../assets/puppets.scpak");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PuppetId {
    Original = 0,
    Sakura = 1,
    Aqua = 2,
    Violet = 3,
    Ember = 4,
}

impl PuppetId {
    pub const ALL: [PuppetId; PUPPET_COUNT] = [
        PuppetId::Original,
        PuppetId::Sakura,
        PuppetId::Aqua,
        PuppetId::Violet,
        PuppetId::Ember,
    ];

    pub fn preset_key(self) -> &'static str {
        match self {
            PuppetId::Original => PRESET_SUPERCOPY_GIRL_LIVE,
            PuppetId::Sakura => PRESET_PUPPET_SAKURA,
            PuppetId::Aqua => PRESET_PUPPET_AQUA,
            PuppetId::Violet => PRESET_PUPPET_VIOLET,
            PuppetId::Ember => PRESET_PUPPET_EMBER,
        }
    }

    pub fn from_preset(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.eq_ignore_ascii_case(PRESET_SUPERCOPY_GIRL_LIVE) {
            Some(PuppetId::Original)
        } else if t.eq_ignore_ascii_case(PRESET_PUPPET_SAKURA) {
            Some(PuppetId::Sakura)
        } else if t.eq_ignore_ascii_case(PRESET_PUPPET_AQUA) {
            Some(PuppetId::Aqua)
        } else if t.eq_ignore_ascii_case(PRESET_PUPPET_VIOLET) {
            Some(PuppetId::Violet)
        } else if t.eq_ignore_ascii_case(PRESET_PUPPET_EMBER) {
            Some(PuppetId::Ember)
        } else {
            None
        }
    }

    pub fn index(self) -> usize {
        self as u8 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PuppetPivots {
    pub neck_x: f32,
    pub neck_y: f32,
    pub chest_x: f32,
    pub chest_y: f32,
    pub forehead_x: f32,
    pub forehead_y: f32,
}

impl Default for PuppetPivots {
    fn default() -> Self {
        Self {
            neck_x: 0.5,
            neck_y: 0.46,
            chest_x: 0.5,
            chest_y: 0.64,
            forehead_x: 0.5,
            forehead_y: 0.22,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PackCharEntry {
    pivots: PuppetPivots,
    layers: [(usize, usize); PUPPET_LAYER_COUNT],
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_f32_le(data: &[u8], off: usize) -> Option<f32> {
    let slice: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(f32::from_le_bytes(slice))
}

fn parse_char_entry(data: &[u8], id: PuppetId) -> Option<PackCharEntry> {
    if data.len() < 16 || &data[0..8] != PACK_MAGIC {
        return None;
    }
    let char_count = read_u32_le(data, 8)? as usize;
    let layers_per_char = read_u32_le(data, 12)? as usize;
    if layers_per_char != PUPPET_LAYER_COUNT || id.index() >= char_count {
        return None;
    }
    let rec_size = 4 + 24 + layers_per_char * 8;
    let mut off = 16 + id.index() * rec_size;
    if off + rec_size > data.len() {
        return None;
    }
    // id byte + 3 pad bytes
    off += 4;
    let pivots = PuppetPivots {
        neck_x: read_f32_le(data, off)?,
        neck_y: read_f32_le(data, off + 4)?,
        chest_x: read_f32_le(data, off + 8)?,
        chest_y: read_f32_le(data, off + 12)?,
        forehead_x: read_f32_le(data, off + 16)?,
        forehead_y: read_f32_le(data, off + 20)?,
    };
    off += 24;
    let mut layers = [(0usize, 0usize); PUPPET_LAYER_COUNT];
    for slot in &mut layers {
        let l_off = read_u32_le(data, off)? as usize;
        let l_len = read_u32_le(data, off + 4)? as usize;
        if l_off.checked_add(l_len)? > data.len() {
            return None;
        }
        *slot = (l_off, l_len);
        off += 8;
    }
    Some(PackCharEntry { pivots, layers })
}

/// Returns the embedded compressed bytes (JPEG for layer 0, RGBA PNG for layers 1..9).
pub fn layer_bytes(id: PuppetId, layer_index: usize) -> Option<&'static [u8]> {
    if layer_index >= PUPPET_LAYER_COUNT {
        return None;
    }
    let entry = parse_char_entry(PUPPET_PACK_BYTES, id)?;
    let (off, len) = entry.layers[layer_index];
    PUPPET_PACK_BYTES.get(off..off + len)
}

/// Returns the normalized pivot anchors for `id`.
pub fn pivots_for(id: PuppetId) -> PuppetPivots {
    parse_char_entry(PUPPET_PACK_BYTES, id)
        .map(|e| e.pivots)
        .unwrap_or_default()
}

/// Decodes an in-memory PNG/JPEG slice into a premultiplied BGRA Direct2D bitmap via WIC.
pub fn decode_bitmap_from_memory(
    target: &ID2D1RenderTarget,
    bytes: &[u8],
) -> Result<ID2D1Bitmap, String> {
    if bytes.is_empty() {
        return Err("Empty puppet layer slice".to_string());
    }
    // SAFETY: COM is initialized on the UI thread; `bytes` outlives `InitializeFromMemory` and
    // decoding (in fact `bytes` is `'static` from `include_bytes!`).
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("WIC stream unavailable: {e}"))?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| format!("WIC stream init failed: {e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("WIC decoder failed: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("WIC frame failed: {e}"))?;
        let converter: IWICFormatConverter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC converter failed: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("WIC convert failed: {e}"))?;
        target
            .CreateBitmapFromWicBitmap(&converter, None)
            .map_err(|e| format!("D2D CreateBitmapFromWicBitmap failed: {e}"))
    }
}

/// Resolved source for a live animated character (built-in `.scpak`, custom editable `rig.json`
/// folder, or real Live2D Cubism `.model3.json` model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PuppetSource {
    BuiltIn(PuppetId),
    CustomRigDir(PathBuf),
    CubismModel3(PathBuf),
}

impl PuppetSource {
    /// Parses a `settings.background_image` string into a `PuppetSource` if it refers to a
    /// built-in Live2D preset, a `rig.json` file/folder, or a `.model3.json` file.
    pub fn from_setting(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.is_empty() {
            return None;
        }
        if let Some(id) = PuppetId::from_preset(t) {
            return Some(PuppetSource::BuiltIn(id));
        }
        let lower = t.to_ascii_lowercase();
        if lower.ends_with(".model3.json") {
            return Some(PuppetSource::CubismModel3(PathBuf::from(t)));
        }
        if lower.ends_with("rig.json") {
            let p = PathBuf::from(t);
            return Some(PuppetSource::CustomRigDir(
                p.parent().map(Path::to_path_buf).unwrap_or(p),
            ));
        }
        let p = Path::new(t);
        if p.is_dir() && p.join("rig.json").is_file() {
            return Some(PuppetSource::CustomRigDir(p.to_path_buf()));
        }
        None
    }
}

/// Parses normalized pivot anchors from an editable `rig.json` file.
pub fn parse_rig_json(json: &str) -> PuppetPivots {
    let extract = |key: &str, def: f32| -> f32 {
        let pat = format!("\"{key}\":");
        let Some(pos) = json.find(&pat) else {
            return def;
        };
        let rest = json[pos + pat.len()..].trim_start();
        let num: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        num.parse::<f32>().unwrap_or(def).clamp(0.05, 0.95)
    };
    let d = PuppetPivots::default();
    PuppetPivots {
        neck_x: extract("neck_x", d.neck_x),
        neck_y: extract("neck_y", d.neck_y),
        chest_x: extract("chest_x", d.chest_x),
        chest_y: extract("chest_y", d.chest_y),
        forehead_x: extract("forehead_x", d.forehead_x),
        forehead_y: extract("forehead_y", d.forehead_y),
    }
}

/// Cached GPU/D2D bitmaps for the currently active character (lazily decoded on switch/device loss).
#[derive(Default)]
pub struct PuppetBitmapSet {
    pub loaded_id: Option<PuppetId>,
    pub loaded_dir: Option<PathBuf>,
    pub layers: [Option<ID2D1Bitmap>; PUPPET_LAYER_COUNT],
    pub pivots: PuppetPivots,
}

impl PuppetBitmapSet {
    pub fn clear(&mut self) {
        self.loaded_id = None;
        self.loaded_dir = None;
        for slot in &mut self.layers {
            *slot = None;
        }
    }

    pub fn ensure_loaded(&mut self, target: &ID2D1RenderTarget, id: PuppetId) -> bool {
        if self.loaded_id == Some(id)
            && self.loaded_dir.is_none()
            && self.layers[2].is_some()
            && self.layers[3].is_some()
        {
            return true;
        }
        self.clear();
        self.pivots = pivots_for(id);
        for idx in 0..PUPPET_LAYER_COUNT {
            if let Some(bytes) = layer_bytes(id, idx) {
                if let Ok(bmp) = decode_bitmap_from_memory(target, bytes) {
                    self.layers[idx] = Some(bmp);
                }
            }
        }
        self.loaded_id = Some(id);
        self.layers[2].is_some() && self.layers[3].is_some()
    }

    /// Loads an editable puppet folder (`rig.json` + `00_bg.jpg` + `01_hair_back.png` .. `08_hair_front.png`).
    pub fn ensure_loaded_from_dir(&mut self, target: &ID2D1RenderTarget, dir: &Path) -> bool {
        if self.loaded_dir.as_deref() == Some(dir)
            && self.layers[2].is_some()
            && self.layers[3].is_some()
        {
            return true;
        }
        self.clear();
        let rig_path = dir.join("rig.json");
        if let Ok(text) = std::fs::read_to_string(&rig_path) {
            self.pivots = parse_rig_json(&text);
        }
        const NAMES: [&str; PUPPET_LAYER_COUNT] = [
            "00_bg.jpg",
            "01_hair_back.png",
            "02_body.png",
            "03_head.png",
            "04_eyes_open.png",
            "05_eyes_closed.png",
            "06_mouth_idle.png",
            "07_mouth_active.png",
            "08_hair_front.png",
        ];
        for (idx, name) in NAMES.iter().enumerate() {
            let p = dir.join(name);
            if let Ok(bytes) = std::fs::read(&p) {
                if let Ok(bmp) = decode_bitmap_from_memory(target, &bytes) {
                    self.layers[idx] = Some(bmp);
                }
            }
        }
        self.loaded_dir = Some(dir.to_path_buf());
        self.layers[2].is_some() && self.layers[3].is_some()
    }
}

/// Per-frame animation inputs passed from `UiModel`.
#[derive(Debug, Clone, Copy)]
pub struct PuppetFrameInput {
    pub phase_sec: f32,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub transfer_t: f32,
    pub complete_t: f32,
    pub reduced_motion: bool,
}

/// Pure computed hierarchical motion state (unit-testable without Direct2D).
#[derive(Debug, Clone, Copy)]
pub struct PuppetMotion {
    pub bg_dx: f32,
    pub bg_dy: f32,
    pub body_scale_x: f32,
    pub body_scale_y: f32,
    pub body_dx: f32,
    pub body_dy: f32,
    pub body_rot_deg: f32,
    pub head_dx: f32,
    pub head_dy: f32,
    pub head_rot_deg: f32,
    pub back_hair_dx: f32,
    pub back_hair_dy: f32,
    pub back_hair_rot_deg: f32,
    pub front_hair_dx: f32,
    pub front_hair_dy: f32,
    pub front_hair_rot_deg: f32,
    pub eye_dx: f32,
    pub eye_dy: f32,
    pub blink_alpha: f32,
    pub mouth_active_alpha: f32,
}

pub fn evaluate_motion(inp: PuppetFrameInput) -> PuppetMotion {
    if inp.reduced_motion {
        return PuppetMotion {
            bg_dx: 0.0,
            bg_dy: 0.0,
            body_scale_x: 1.0,
            body_scale_y: 1.0,
            body_dx: 0.0,
            body_dy: 0.0,
            body_rot_deg: 0.0,
            head_dx: 0.0,
            head_dy: 0.0,
            head_rot_deg: 0.0,
            back_hair_dx: 0.0,
            back_hair_dy: 0.0,
            back_hair_rot_deg: 0.0,
            front_hair_dx: 0.0,
            front_hair_dy: 0.0,
            front_hair_rot_deg: 0.0,
            eye_dx: 0.0,
            eye_dy: 0.0,
            blink_alpha: 0.0,
            mouth_active_alpha: inp.complete_t.max(inp.transfer_t * 0.5).clamp(0.0, 1.0),
        };
    }

    let t = inp.phase_sec;
    let cx = inp.cursor_x.clamp(-1.0, 1.0);
    let cy = inp.cursor_y.clamp(-1.0, 1.0);
    let energy = 1.0 + inp.transfer_t.clamp(0.0, 1.0) * 0.45;
    let celebrate = (inp.complete_t.clamp(0.0, 1.0) * PI).sin();

    // Organic breathing & secondary harmonic waves
    let breath = (t * 1.95).sin();
    let sway = (t * 0.85).sin();
    let lag_sway = ((t - 0.38) * 0.85).sin();
    let bangs_wave = (t * 1.42 + 0.6).sin();

    // Natural single + occasional double blink (8.2s cycle)
    let cycle = t.rem_euclid(8.2);
    let blink_curve = |local: f32| -> f32 {
        if (0.0..0.15).contains(&local) {
            (local / 0.15 * PI).sin()
        } else {
            0.0
        }
    };
    let blink = blink_curve(cycle - 3.4)
        .max(blink_curve(cycle - 7.1))
        .max(blink_curve(cycle - 7.36))
        .max(celebrate * 0.85);

    let body_dx = sway * 3.0 * energy + cx * 4.5;
    let body_dy = -breath * 2.4 * energy + cy * 2.5 - celebrate * 5.5;
    let body_rot_deg = sway * 0.55 * energy + cx * 0.45;

    let head_dx = body_dx + cx * 5.5 + sway * 1.8 * energy;
    let head_dy = body_dy - breath * 1.2 * energy + cy * 3.5;
    let head_rot_deg = body_rot_deg + sway * 1.15 * energy + cx * 2.25;

    let back_hair_dx = body_dx - cx * 4.0 + lag_sway * 5.5 * energy;
    let back_hair_dy = body_dy + breath * 1.2;
    let back_hair_rot_deg = body_rot_deg + lag_sway * 2.2 * energy - cx * 1.1;

    let front_hair_dx = head_dx + cx * 2.4 + bangs_wave * 2.2 * energy;
    let front_hair_dy = head_dy + cy * 1.1;
    let front_hair_rot_deg = head_rot_deg + bangs_wave * 1.45 * energy + cx * 0.65;

    PuppetMotion {
        bg_dx: -cx * 6.0,
        bg_dy: -cy * 4.0,
        body_scale_x: 1.0 + breath * 0.0065 * energy,
        body_scale_y: 1.0 + breath * 0.0115 * energy,
        body_dx,
        body_dy,
        body_rot_deg,
        head_dx,
        head_dy,
        head_rot_deg,
        back_hair_dx,
        back_hair_dy,
        back_hair_rot_deg,
        front_hair_dx,
        front_hair_dy,
        front_hair_rot_deg,
        eye_dx: cx * 3.2,
        eye_dy: cy * 2.1,
        blink_alpha: blink.clamp(0.0, 1.0),
        mouth_active_alpha: (celebrate * 0.95)
            .max(inp.transfer_t.clamp(0.0, 1.0) * 0.72)
            .clamp(0.0, 1.0),
    }
}

fn transform_around_pivot(
    pivot: D2D_POINT_2F,
    scale_x: f32,
    scale_y: f32,
    rot_deg: f32,
    tx: f32,
    ty: f32,
) -> Matrix3x2 {
    let rad = rot_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let a = c * scale_x;
    let b = s * scale_x;
    let d = -s * scale_y;
    let e = c * scale_y;
    Matrix3x2 {
        M11: a,
        M12: b,
        M21: d,
        M22: e,
        M31: pivot.x + tx - (a * pivot.x + d * pivot.y),
        M32: pivot.y + ty - (b * pivot.x + e * pivot.y),
    }
}

/// Renders all 9 articulated layers onto `target` covering `client`.
pub fn draw_puppet_on_target(
    target: &ID2D1RenderTarget,
    client: D2D_RECT_F,
    set: &PuppetBitmapSet,
    inp: PuppetFrameInput,
) -> bool {
    if set.layers[2].is_none() || set.layers[3].is_none() {
        return false;
    }
    let width = theme::width(client);
    let height = theme::height(client);
    if width <= 1.0 || height <= 1.0 {
        return false;
    }

    let m = evaluate_motion(inp);
    let mut prev_xf = Matrix3x2::identity();
    unsafe { target.GetTransform(&mut prev_xf) };

    // 1. Ambient atmospheric backdrop (cover-fit with subtle reverse parallax + 4% overscan)
    if let Some(bg_bmp) = set.layers[0].as_ref() {
        let sz = unsafe { bg_bmp.GetSize() };
        let (bx, by, bw, bh) = background::cover_rect(sz.width, sz.height, width, height);
        let ov = 1.045f32;
        let dw = bw * ov;
        let dh = bh * ov;
        let cx = client.left + bx + bw * 0.5 + m.bg_dx;
        let cy = client.top + by + bh * 0.5 + m.bg_dy;
        let bg_dest = theme::rect(cx - dw * 0.5, cy - dh * 0.5, cx + dw * 0.5, cy + dh * 0.5);
        unsafe {
            target.SetTransform(&prev_xf);
            target.DrawBitmap(
                bg_bmp,
                Some(&bg_dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    // 2. Character portrait placement: anchored to right-center, full height with slight overscan
    //    so shoulders stay grounded at the bottom edge and the face remains clear beside left UI.
    let Some(body_bmp) = set.layers[2].as_ref() else {
        return false;
    };
    let psz = unsafe { body_bmp.GetSize() };
    let aspect = if psz.height > 1.0 {
        psz.width / psz.height
    } else {
        0.75
    };
    let char_h = (height * 1.04).max(320.0);
    let char_w = char_h * aspect;
    // Right-weighted hero anchor (68% across window width, clamped so she never clips off right edge)
    let right_edge = (client.right + char_w * 0.05).max(client.left + char_w);
    let ideal_left = (client.left + width * 0.72 - char_w * 0.5)
        .min(right_edge - char_w)
        .max(client.left + (width - char_w) * 0.5);
    let char_rect = theme::rect(
        ideal_left,
        client.bottom - char_h + 12.0,
        ideal_left + char_w,
        client.bottom + 12.0,
    );

    let pv = set.pivots;
    let chest_pivot = D2D_POINT_2F {
        x: char_rect.left + char_w * pv.chest_x,
        y: char_rect.top + char_h * pv.chest_y,
    };
    let neck_pivot = D2D_POINT_2F {
        x: char_rect.left + char_w * pv.neck_x,
        y: char_rect.top + char_h * pv.neck_y,
    };
    let forehead_pivot = D2D_POINT_2F {
        x: char_rect.left + char_w * pv.forehead_x,
        y: char_rect.top + char_h * pv.forehead_y,
    };

    let draw_layer = |layer_idx: usize, xf: Matrix3x2, opacity: f32| {
        if opacity <= 0.005 {
            return;
        }
        if let Some(bmp) = set.layers[layer_idx].as_ref() {
            unsafe {
                target.SetTransform(&xf);
                target.DrawBitmap(
                    bmp,
                    Some(&char_rect),
                    opacity.clamp(0.0, 1.0),
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
    };

    // Layer 1: Back Hair (phase-lagged sway behind body)
    let xf_back_hair = transform_around_pivot(
        neck_pivot,
        m.body_scale_x,
        m.body_scale_y,
        m.back_hair_rot_deg,
        m.back_hair_dx,
        m.back_hair_dy,
    );
    draw_layer(1, xf_back_hair, 0.98);

    // Layer 2: Torso / Body (chest breathing)
    let xf_body = transform_around_pivot(
        chest_pivot,
        m.body_scale_x,
        m.body_scale_y,
        m.body_rot_deg,
        m.body_dx,
        m.body_dy,
    );
    draw_layer(2, xf_body, 1.0);

    // Layer 3: Head & Face (neck-pivoted tilt + cursor look)
    let xf_head = transform_around_pivot(
        neck_pivot,
        1.0,
        1.0,
        m.head_rot_deg,
        m.head_dx,
        m.head_dy,
    );
    draw_layer(3, xf_head, 1.0);

    // Layer 4 & 5: Eyes (cursor gaze offset + smooth blink crossfade)
    let xf_eyes_open = transform_around_pivot(
        neck_pivot,
        1.0,
        1.0,
        m.head_rot_deg,
        m.head_dx + m.eye_dx,
        m.head_dy + m.eye_dy,
    );
    if m.blink_alpha < 0.99 {
        draw_layer(4, xf_eyes_open, 1.0 - m.blink_alpha);
    }
    if m.blink_alpha > 0.01 {
        draw_layer(5, xf_head, m.blink_alpha);
    }

    // Layer 6 & 7: Mouth (calm idle ↔ cheerful active/celebrate crossfade)
    if m.mouth_active_alpha < 0.99 {
        draw_layer(6, xf_head, 1.0 - m.mouth_active_alpha);
    }
    if m.mouth_active_alpha > 0.01 {
        draw_layer(7, xf_head, m.mouth_active_alpha);
    }

    // Layer 8: Front Hair / Bangs (independent forehead-pivoted spring sway)
    let xf_front_hair = transform_around_pivot(
        forehead_pivot,
        1.0,
        1.0,
        m.front_hair_rot_deg,
        m.front_hair_dx,
        m.front_hair_dy,
    );
    draw_layer(8, xf_front_hair, 1.0);

    unsafe { target.SetTransform(&prev_xf) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puppet_pack_contains_all_five_characters_and_nine_valid_layers() {
        for id in PuppetId::ALL {
            assert_eq!(PuppetId::from_preset(id.preset_key()), Some(id));
            let pv = pivots_for(id);
            assert!((0.1..0.9).contains(&pv.neck_x), "neck_x out of range for {id:?}");
            assert!((0.1..0.9).contains(&pv.neck_y), "neck_y out of range for {id:?}");
            assert!((0.1..0.9).contains(&pv.chest_y), "chest_y out of range for {id:?}");
            assert!((0.05..0.6).contains(&pv.forehead_y), "forehead_y out of range for {id:?}");

            // Layer 0 must be a valid JPEG backdrop
            let bg = layer_bytes(id, 0).expect("backdrop missing");
            assert!(bg.len() > 2048 && bg[0] == 0xFF && bg[1] == 0xD8, "invalid JPEG backdrop for {id:?}");

            // Layers 1..9 must be valid transparent PNGs
            for l in 1..PUPPET_LAYER_COUNT {
                let png = layer_bytes(id, l).expect("PNG layer missing");
                assert!(
                    png.len() > 100 && &png[0..8] == b"\x89PNG\r\n\x1a\n",
                    "invalid PNG signature for {id:?} layer {l}"
                );
            }
        }
    }

    #[test]
    fn reduced_motion_freezes_puppet_to_static_pose() {
        let m = evaluate_motion(PuppetFrameInput {
            phase_sec: 3.45,
            cursor_x: 0.9,
            cursor_y: -0.7,
            transfer_t: 0.0,
            complete_t: 0.0,
            reduced_motion: true,
        });
        assert_eq!(m.head_rot_deg, 0.0);
        assert_eq!(m.body_dx, 0.0);
        assert_eq!(m.blink_alpha, 0.0);
        assert_eq!(m.body_scale_y, 1.0);
    }

    #[test]
    fn animated_motion_produces_bounded_live_transforms_and_blink() {
        let m = evaluate_motion(PuppetFrameInput {
            phase_sec: 3.475, // peak of first blink at 3.4 + 0.075
            cursor_x: 0.8,
            cursor_y: -0.5,
            transfer_t: 0.8,
            complete_t: 0.0,
            reduced_motion: false,
        });
        assert!(m.blink_alpha > 0.9, "expected blink peak, got {}", m.blink_alpha);
        assert!(m.head_rot_deg.abs() > 0.5 && m.head_rot_deg.abs() < 10.0);
        assert!(m.eye_dx > 1.0 && m.eye_dy < -0.5);
        assert!(m.mouth_active_alpha > 0.4);
    }
}
