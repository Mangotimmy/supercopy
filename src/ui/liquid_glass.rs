//! Cached Liquid Glass material for static wallpapers AND real-time animated Live2D puppets.
//!
//! - **Static Wallpaper Mode**: The background image is center-cropped to the client, blurred
//!   (three separable box passes approximating 8–35 DIP Gaussian), saturated, and cached as one
//!   Direct2D bitmap. Rebuilt only on strength, client size, or path change.
//! - **Live Animated Puppet Mode**: Each active frame renders the articulated puppet into a
//!   cached offscreen `ID2D1BitmapRenderTarget` (full-res in GPU/Hybrid; 0.5× half-res in
//!   `ComputeMode::Cpu`). On Tier 2/3 (`ID2D1DeviceContext`), cached `CLSID_D2D1GaussianBlur` +
//!   `CLSID_D2D1Saturation` GPU effects produce a live frosted copy exposed via a window-aligned
//!   `ID2D1BitmapBrush` so every card and sidebar refracts the live animation behind rounded
//!   corners with zero per-frame COM allocations. When unfocused (`freeze_frame = true`), the
//!   previous frame's sharp + frosted bitmaps are reused at 0% GPU/CPU cost.

use std::cell::RefCell;

use windows::core::Interface;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, ID2D1Bitmap, ID2D1BitmapBrush,
    ID2D1BitmapRenderTarget, ID2D1DeviceContext, ID2D1Effect, ID2D1GradientStopCollection,
    ID2D1Image, ID2D1LinearGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT,
    D2D1_ROUNDED_RECT, D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::ui::background::{self, GlassParams};

struct GlassBrushes {
    tint: ID2D1SolidColorBrush,
    tint_hover: ID2D1SolidColorBrush,
    scrim: ID2D1SolidColorBrush,
    rim: ID2D1LinearGradientBrush,
    highlight: ID2D1SolidColorBrush,
}

struct Cache {
    bitmap_key: u64,
    brush_key: u64,
    width: u32,
    height: u32,
    dpi: u32,
    path: String,
    bitmap: ID2D1Bitmap,
    brushes: GlassBrushes,
}

struct LiveCache {
    width: u32,
    height: u32,
    dpi: u32,
    cpu_only: bool,
    brush_key: u64,
    puppet_rt: ID2D1BitmapRenderTarget,
    blur_rt: ID2D1BitmapRenderTarget,
    blur_brush: ID2D1BitmapBrush,
    base_brush_xf: Matrix3x2,
    blur_dc: Option<ID2D1DeviceContext>,
    blur_effect: Option<ID2D1Effect>,
    sat_effect: Option<ID2D1Effect>,
    brushes: GlassBrushes,
    has_valid_frame: bool,
}

struct State {
    active: bool,
    global_mode: bool,
    live_mode: bool,
    strength: f32,
    params: GlassParams,
    path: String,
    failed_path: Option<String>,
    cards: Vec<D2D_RECT_F>,
    cache: Option<Cache>,
    live_cache: Option<LiveCache>,
}

impl State {
    fn new() -> Self {
        Self {
            active: false,
            global_mode: false,
            live_mode: false,
            strength: 0.0,
            params: background::glass_params(0.5),
            path: String::new(),
            failed_path: None,
            cards: Vec::new(),
            cache: None,
            live_cache: None,
        }
    }
}

/// Owns the card list for the current settings frame and the cached static/live blurred backdrops.
pub struct LiquidGlass {
    state: RefCell<State>,
}

impl Default for LiquidGlass {
    fn default() -> Self {
        Self {
            state: RefCell::new(State::new()),
        }
    }
}

impl LiquidGlass {
    /// Starts a settings frame and returns a guard that ends it automatically.
    pub fn frame<'a>(
        &'a self,
        active: bool,
        strength: f32,
        path: &str,
        cards: Vec<D2D_RECT_F>,
    ) -> GlassFrame<'a> {
        self.begin(active, strength, path, cards);
        GlassFrame(self)
    }

    /// Starts a global Liquid Glass frame covering ALL tabs, cards, and sidebar (static wallpaper).
    pub fn begin_global(&self, active: bool, params: GlassParams, path: &str) {
        let mut st = self.state.borrow_mut();
        st.active = active && !path.trim().is_empty();
        st.global_mode = st.active;
        st.live_mode = false;
        st.params = params;
        if st.path != path {
            st.path = path.to_owned();
            st.failed_path = None;
            st.cache = None;
        }
        st.cards.clear();
    }

    /// Starts a settings frame: records the visible card rectangles and the active material.
    pub fn begin(&self, active: bool, strength: f32, path: &str, cards: Vec<D2D_RECT_F>) {
        let mut st = self.state.borrow_mut();
        st.active = active && !path.trim().is_empty() && strength > 0.01;
        st.global_mode = false;
        st.live_mode = false;
        st.strength = strength.clamp(0.0, 1.0);
        st.params = background::glass_params(st.strength);
        if st.path != path {
            st.path = path.to_owned();
            st.failed_path = None;
            st.cache = None;
        }
        st.cards = if st.active { cards } else { Vec::new() };
    }

    /// Pre-pass called **before** the main `target.BeginDraw()`: renders the animated Live2D-style
    /// puppet into `puppet_rt`, generates the live frosted blur copy in `blur_rt`, and updates
    /// `blur_brush`. Running this outside the main `BeginDraw()` avoids nested `BeginDraw()` on
    /// DXGI SwapChain1 drivers and guarantees zero re-entrant `RefCell` borrows.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_live_puppet_frame<F>(
        &self,
        target: &ID2D1RenderTarget,
        client: D2D_RECT_F,
        dpi: u32,
        params: GlassParams,
        force_redraw: bool,
        freeze_frame: bool,
        cpu_only: bool,
        draw_puppet: F,
    ) -> bool
    where
        F: FnOnce(&ID2D1RenderTarget, D2D_RECT_F) -> bool,
    {
        let pixel = unsafe { target.GetPixelSize() };
        if pixel.width == 0 || pixel.height == 0 {
            return false;
        }
        let dip_size = unsafe { target.GetSize() };
        if dip_size.width <= 1.0 || dip_size.height <= 1.0 {
            return false;
        }

        let brush_key = compute_brush_key(params);
        let mut st = self.state.borrow_mut();
        st.params = params;
        st.cards.clear();

        let rebuild_live = match st.live_cache.as_ref() {
            Some(lc) => {
                lc.width != pixel.width
                    || lc.height != pixel.height
                    || lc.dpi != dpi
                    || lc.cpu_only != cpu_only
            }
            None => true,
        };
        if rebuild_live {
            st.live_cache =
                build_live_cache(target, dip_size, pixel, dpi, cpu_only, params, brush_key).ok();
        } else if let Some(lc) = st.live_cache.as_mut() {
            if lc.brush_key != brush_key {
                if let Ok(brushes) = build_brushes(target, params) {
                    lc.brushes = brushes;
                    lc.brush_key = brush_key;
                }
            }
        }

        let Some(lc) = st.live_cache.as_mut() else {
            return false;
        };

        if force_redraw || !freeze_frame || !lc.has_valid_frame {
            // 1. Render sharp animated puppet into `puppet_rt`
            let puppet_rt_base: ID2D1RenderTarget = lc.puppet_rt.clone().into();
            let clear = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            unsafe {
                puppet_rt_base.BeginDraw();
                puppet_rt_base.Clear(Some(&clear));
            }
            let drawn = draw_puppet(&puppet_rt_base, client);
            let end_ok = unsafe { puppet_rt_base.EndDraw(None, None) }.is_ok();
            if !drawn || !end_ok {
                lc.has_valid_frame = false;
                return false;
            }

            // 2. Produce live frosted blur + saturation into `blur_rt`
            if let Ok(puppet_bmp) = unsafe { lc.puppet_rt.GetBitmap() } {
                let blur_rt_base: ID2D1RenderTarget = lc.blur_rt.clone().into();
                let blur_dip = unsafe { blur_rt_base.GetSize() };
                let blur_full = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: blur_dip.width,
                    bottom: blur_dip.height,
                };
                unsafe {
                    blur_rt_base.BeginDraw();
                    blur_rt_base.Clear(Some(&clear));
                }

                let mut used_gpu_effect = false;
                if !cpu_only {
                    if let (Some(dc), Some(blur_fx), Some(sat_fx)) = (
                        lc.blur_dc.as_ref(),
                        lc.blur_effect.as_ref(),
                        lc.sat_effect.as_ref(),
                    ) {
                        let scale_x = blur_dip.width / dip_size.width.max(1.0);
                        let scale_y = blur_dip.height / dip_size.height.max(1.0);
                        let sd: f32 = (params.sigma * scale_x).clamp(0.4, 24.0);
                        let sat: f32 = params.saturation.clamp(0.0, 2.0);
                        let bmp_img: ID2D1Image = puppet_bmp.clone().into();
                        unsafe {
                            blur_fx.SetInput(0, &bmp_img, true);
                            let _ = blur_fx.SetValue(
                                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                                D2D1_PROPERTY_TYPE_FLOAT,
                                std::slice::from_raw_parts(&sd as *const f32 as *const u8, 4),
                            );
                            if let Ok(blur_out) = blur_fx.GetOutput() {
                                sat_fx.SetInput(0, &blur_out, true);
                                let _ = sat_fx.SetValue(
                                    D2D1_SATURATION_PROP_SATURATION.0 as u32,
                                    D2D1_PROPERTY_TYPE_FLOAT,
                                    std::slice::from_raw_parts(&sat as *const f32 as *const u8, 4),
                                );
                                if let Ok(sat_out) = sat_fx.GetOutput() {
                                    let xf = Matrix3x2 {
                                        M11: scale_x,
                                        M12: 0.0,
                                        M21: 0.0,
                                        M22: scale_y,
                                        M31: 0.0,
                                        M32: 0.0,
                                    };
                                    dc.SetTransform(&xf);
                                    dc.DrawImage(
                                        &sat_out,
                                        None,
                                        None,
                                        D2D1_INTERPOLATION_MODE_LINEAR,
                                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                                    );
                                    dc.SetTransform(&Matrix3x2::identity());
                                    used_gpu_effect = true;
                                }
                            }
                        }
                    }
                }
                if !used_gpu_effect {
                    unsafe {
                        blur_rt_base.SetTransform(&Matrix3x2::identity());
                        blur_rt_base.DrawBitmap(
                            &puppet_bmp,
                            Some(&blur_full),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }
                let _ = unsafe { blur_rt_base.EndDraw(None, None) };

                let bmp_size = unsafe {
                    lc.blur_rt
                        .GetBitmap()
                        .map(|b| b.GetSize())
                        .unwrap_or(blur_dip)
                };
                let brush_xf = Matrix3x2 {
                    M11: dip_size.width / bmp_size.width.max(1.0),
                    M12: 0.0,
                    M21: 0.0,
                    M22: dip_size.height / bmp_size.height.max(1.0),
                    M31: 0.0,
                    M32: 0.0,
                };
                unsafe { lc.blur_brush.SetTransform(&brush_xf) };
                lc.base_brush_xf = brush_xf;
                lc.has_valid_frame = true;
            }
        }

        lc.has_valid_frame
    }

    /// Called **inside** `target.BeginDraw()`: paints the already-prepared sharp puppet backdrop +
    /// subtle scrim onto `target` and activates live frosted glass for all subsequent cards/sidebar.
    pub fn draw_live_backdrop(&self, target: &ID2D1RenderTarget, client: D2D_RECT_F) -> bool {
        let mut st = self.state.borrow_mut();
        let Some(lc) = st.live_cache.as_ref() else {
            st.active = false;
            st.live_mode = false;
            return false;
        };
        if !lc.has_valid_frame {
            st.active = false;
            st.live_mode = false;
            return false;
        }
        if let Ok(puppet_bmp) = unsafe { lc.puppet_rt.GetBitmap() } {
            unsafe {
                target.DrawBitmap(
                    &puppet_bmp,
                    Some(&client),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
                target.FillRectangle(&client, &lc.brushes.scrim);
            }
            st.active = true;
            st.global_mode = true;
            st.live_mode = true;
            true
        } else {
            st.active = false;
            st.live_mode = false;
            false
        }
    }

    /// Marks the cached live puppet frame dirty so the next paint re-renders it (e.g. character switch).
    pub fn invalidate_live_frame(&self) {
        let mut st = self.state.borrow_mut();
        if let Some(lc) = st.live_cache.as_mut() {
            lc.has_valid_frame = false;
        }
    }

    /// Ends a settings frame so later pages cannot accidentally hit a card rectangle.
    pub fn end(&self) {
        let mut st = self.state.borrow_mut();
        st.active = false;
        st.global_mode = false;
        st.live_mode = false;
        st.cards.clear();
    }

    /// Drops all cached bitmaps & offscreen targets (device loss / background change).
    pub fn invalidate(&self) {
        let mut st = self.state.borrow_mut();
        st.cache = None;
        st.live_cache = None;
        st.failed_path = None;
    }

    /// Paints the blurred backdrop once for static Liquid Glass mode.
    pub fn draw_backdrop(&self, target: &ID2D1RenderTarget, dpi: u32) -> bool {
        let mut st = self.state.borrow_mut();
        if !st.active || st.live_mode {
            return false;
        }
        self.ensure_cache(&mut st, target, dpi);
        let Some(cache) = st.cache.as_ref() else {
            return false;
        };
        // SAFETY: both objects belong to the live render target.
        unsafe {
            let size = target.GetSize();
            let full = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: size.width,
                bottom: size.height,
            };
            target.DrawBitmap(
                &cache.bitmap,
                Some(&full),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            target.FillRectangle(&full, &cache.brushes.scrim);
        };
        true
    }

    /// Draws the tint + rim light for any card/surface (global mode) or a registered settings card.
    pub fn draw_card(&self, target: &ID2D1RenderTarget, rect: D2D_RECT_F, dpi: u32) -> bool {
        self.draw_surface_ex(target, rect, crate::ui::theme::RADIUS_MD, dpi, false)
    }

    /// Draws a rounded Liquid Glass surface (default non-hovered state).
    pub fn draw_surface(
        &self,
        target: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        radius: f32,
        dpi: u32,
    ) -> bool {
        self.draw_surface_ex(target, rect, radius, dpi, false)
    }

    /// Draws a rounded Liquid Glass surface with optional translucent hover sheen.
    /// In live-puppet mode, fills with the real-time frosted `blur_brush` first so the moving
    /// character visibly refracts behind the card.
    pub fn draw_surface_ex(
        &self,
        target: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        radius: f32,
        dpi: u32,
        hovered: bool,
    ) -> bool {
        let mut st = self.state.borrow_mut();
        if !st.active {
            return false;
        }
        if !st.global_mode {
            let same_card = st.cards.iter().any(|card| {
                (card.left - rect.left).abs() < 0.01
                    && (card.top - rect.top).abs() < 0.01
                    && (card.right - rect.right).abs() < 0.01
                    && (card.bottom - rect.bottom).abs() < 0.01
            });
            if !same_card {
                return false;
            }
        }
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };

        if st.live_mode {
            let Some(lc) = st.live_cache.as_ref() else {
                return false;
            };
            unsafe {
                // Keep the window-space blurred backdrop brush pinned to live screen pixels even
                // inside scrolled containers (Settings) or scaled modals (scale-in animation),
                // preventing D2D1_EXTEND_MODE_CLAMP from stretching the bottom row vertically.
                let mut cur_xf = Matrix3x2::identity();
                target.GetTransform(&mut cur_xf);
                let aligned_xf = compose_window_aligned_brush_transform(lc.base_brush_xf, cur_xf);
                lc.blur_brush.SetTransform(&aligned_xf);
                // 1. Live Gaussian-blurred puppet behind this rounded card
                target.FillRoundedRectangle(&rr, &lc.blur_brush);
                lc.blur_brush.SetTransform(&lc.base_brush_xf);
                // 2. Translucent frosted glass tint (with gentle translucent hover sheen)
                target.FillRoundedRectangle(
                    &rr,
                    if hovered {
                        &lc.brushes.tint_hover
                    } else {
                        &lc.brushes.tint
                    },
                );
                // 3. Diagonal specular rim light
                lc.brushes.rim.SetStartPoint(D2D_POINT_2F {
                    x: rect.left,
                    y: rect.top,
                });
                lc.brushes.rim.SetEndPoint(D2D_POINT_2F {
                    x: rect.right,
                    y: rect.bottom,
                });
                target.DrawRoundedRectangle(&rr, &lc.brushes.rim, if hovered { 1.4 } else { 1.2 }, None);
                // 4. Subtle top inner glass highlight
                target.DrawLine(
                    D2D_POINT_2F {
                        x: rect.left + radius,
                        y: rect.top + 1.0,
                    },
                    D2D_POINT_2F {
                        x: rect.right - radius,
                        y: rect.top + 1.0,
                    },
                    &lc.brushes.highlight,
                    1.0,
                    None,
                );
            }
            return true;
        }

        self.ensure_cache(&mut st, target, dpi);
        let Some(cache) = st.cache.as_ref() else {
            return false;
        };
        unsafe {
            target.FillRoundedRectangle(
                &rr,
                if hovered {
                    &cache.brushes.tint_hover
                } else {
                    &cache.brushes.tint
                },
            );
            cache.brushes.rim.SetStartPoint(D2D_POINT_2F {
                x: rect.left,
                y: rect.top,
            });
            cache.brushes.rim.SetEndPoint(D2D_POINT_2F {
                x: rect.right,
                y: rect.bottom,
            });
            target.DrawRoundedRectangle(
                &rr,
                &cache.brushes.rim,
                if hovered { 1.4 } else { 1.2 },
                None,
            );
            target.DrawLine(
                D2D_POINT_2F {
                    x: rect.left + radius,
                    y: rect.top + 1.0,
                },
                D2D_POINT_2F {
                    x: rect.right - radius,
                    y: rect.top + 1.0,
                },
                &cache.brushes.highlight,
                1.0,
                None,
            );
        }
        true
    }

    /// Returns `true` when Liquid Glass (static wallpaper or live animated puppet) is active for
    /// the current frame.
    pub fn is_active(&self) -> bool {
        self.state.borrow().active
    }

    /// Draws a full-bleed rectangular Liquid Glass chrome panel (e.g., left navigation rail or
    /// bottom footer bar) with frosted refraction and tint, without rounded card rims.
    pub fn draw_panel(&self, target: &ID2D1RenderTarget, rect: D2D_RECT_F, dpi: u32) -> bool {
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return false;
        }
        let mut st = self.state.borrow_mut();
        if !st.active || !st.global_mode {
            return false;
        }
        if st.live_mode {
            let Some(lc) = st.live_cache.as_ref() else {
                return false;
            };
            unsafe {
                let mut cur_xf = Matrix3x2::identity();
                target.GetTransform(&mut cur_xf);
                let aligned_xf = compose_window_aligned_brush_transform(lc.base_brush_xf, cur_xf);
                lc.blur_brush.SetTransform(&aligned_xf);
                target.FillRectangle(&rect, &lc.blur_brush);
                lc.blur_brush.SetTransform(&lc.base_brush_xf);
                target.FillRectangle(&rect, &lc.brushes.tint);
            }
            return true;
        }

        self.ensure_cache(&mut st, target, dpi);
        let Some(cache) = st.cache.as_ref() else {
            return false;
        };
        unsafe {
            target.FillRectangle(&rect, &cache.brushes.tint);
        }
        true
    }

    fn ensure_cache(&self, st: &mut State, target: &ID2D1RenderTarget, dpi: u32) {
        if st.failed_path.as_deref() == Some(st.path.as_str()) {
            return;
        }
        let params = st.params;
        let pixel = unsafe { target.GetPixelSize() };
        let bitmap_key: u64 = (((params.sigma * 10.0).round() as u64) & 0xFFFF)
            | ((((params.saturation * 100.0).round() as u64) & 0xFF) << 16);
        let brush_key = compute_brush_key(params);
        let rebuild_bitmap = match st.cache.as_ref() {
            Some(cache) => {
                cache.bitmap_key != bitmap_key
                    || cache.width != pixel.width
                    || cache.height != pixel.height
                    || cache.dpi != dpi
                    || cache.path != st.path
            }
            None => true,
        };
        if rebuild_bitmap {
            match build_cache(target, &st.path, pixel, dpi, params, bitmap_key, brush_key) {
                Ok(cache) => st.cache = Some(cache),
                Err(()) => {
                    st.cache = None;
                    st.failed_path = Some(st.path.clone());
                }
            }
        } else if let Some(cache) = st.cache.as_mut() {
            if cache.brush_key != brush_key {
                if let Ok(brushes) = build_brushes(target, params) {
                    cache.brushes = brushes;
                    cache.brush_key = brush_key;
                }
            }
        }
    }
}

/// RAII wrapper that clears the card list at the end of a settings frame.
pub struct GlassFrame<'a>(&'a LiquidGlass);

impl Drop for GlassFrame<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

fn compute_brush_key(params: GlassParams) -> u64 {
    (((params.tint_alpha * 100.0).round() as u64) & 0xFF)
        | ((((params.rim_alpha * 100.0).round() as u64) & 0xFF) << 8)
        | ((((params.surface_alpha * 100.0).round() as u64) & 0xFF) << 16)
}

fn build_brushes(target: &ID2D1RenderTarget, params: GlassParams) -> Result<GlassBrushes, ()> {
    let base_a = (params.tint_alpha * 0.65 + params.surface_alpha * 0.35).clamp(0.14, 0.82);
    let tint = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.08,
                g: 0.08,
                b: 0.11,
                a: base_a,
            },
            None,
        )
    }
    .map_err(|_| ())?;
    // Subtle translucent hover lift — keeps full frosted glass refraction without turning opaque grey!
    let tint_hover = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.16,
                g: 0.17,
                b: 0.22,
                a: (base_a + 0.07).clamp(0.20, 0.86),
            },
            None,
        )
    }
    .map_err(|_| ())?;
    let highlight = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: (0.14 + params.rim_alpha * 0.22).clamp(0.12, 0.34),
            },
            None,
        )
    }
    .map_err(|_| ())?;
    let scrim = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.02,
                g: 0.02,
                b: 0.04,
                a: (0.18 + 0.22 * (params.tint_alpha - 0.20) / 0.45).clamp(0.06, 0.56),
            },
            None,
        )
    }
    .map_err(|_| ())?;
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: params.rim_alpha,
            },
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.06,
            },
        },
    ];
    let collection: ID2D1GradientStopCollection = unsafe {
        target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
    }
    .map_err(|_| ())?;
    let rim = unsafe {
        target.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                endPoint: D2D_POINT_2F { x: 1.0, y: 1.0 },
            },
            None,
            &collection,
        )
    }
    .map_err(|_| ())?;
    Ok(GlassBrushes {
        tint,
        tint_hover,
        scrim,
        rim,
        highlight,
    })
}

fn build_live_cache(
    target: &ID2D1RenderTarget,
    dip_size: D2D_SIZE_F,
    pixel: D2D_SIZE_U,
    dpi: u32,
    cpu_only: bool,
    params: GlassParams,
    brush_key: u64,
) -> Result<LiveCache, ()> {
    let pf = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    // In CPU-Only mode render puppet offscreen at 0.5x pixels (still full DIP space) for smooth performance.
    let puppet_px = if cpu_only {
        D2D_SIZE_U {
            width: (pixel.width / 2).max(64),
            height: (pixel.height / 2).max(64),
        }
    } else {
        pixel
    };
    let puppet_rt = unsafe {
        target.CreateCompatibleRenderTarget(
            Some(&dip_size),
            Some(&puppet_px),
            Some(&pf),
            D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
        )
    }
    .map_err(|_| ())?;

    // Frosted blur target: 0.5x linear in GPU/Hybrid (4x fewer shader pixels), ~0.22x in CPU-Only
    // so linear upsampling delivers soft frosted diffusion without any D3D11 shader dependency.
    let blur_scale = if cpu_only { 0.22f32 } else { 0.50f32 };
    let blur_dip = D2D_SIZE_F {
        width: (dip_size.width * blur_scale).max(48.0),
        height: (dip_size.height * blur_scale).max(48.0),
    };
    let blur_px = D2D_SIZE_U {
        width: ((pixel.width as f32 * blur_scale).round() as u32).clamp(48, pixel.width),
        height: ((pixel.height as f32 * blur_scale).round() as u32).clamp(48, pixel.height),
    };
    let blur_rt = unsafe {
        target.CreateCompatibleRenderTarget(
            Some(&blur_dip),
            Some(&blur_px),
            Some(&pf),
            D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
        )
    }
    .map_err(|_| ())?;

    let blur_bmp = unsafe { blur_rt.GetBitmap() }.map_err(|_| ())?;
    let bmp_props = D2D1_BITMAP_BRUSH_PROPERTIES {
        extendModeX: D2D1_EXTEND_MODE_CLAMP,
        extendModeY: D2D1_EXTEND_MODE_CLAMP,
        interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    };
    let blur_brush = unsafe { target.CreateBitmapBrush(&blur_bmp, Some(&bmp_props), None) }
        .map_err(|_| ())?;

    // Only allocate GPU ID2D1Effect pipeline when NOT in CPU-Only mode (Invariant #9 & #15).
    let (blur_dc, blur_effect, sat_effect) = if !cpu_only {
        if let Ok(dc) = blur_rt.cast::<ID2D1DeviceContext>() {
            let bfx = unsafe { dc.CreateEffect(&CLSID_D2D1GaussianBlur) }.ok();
            if let Some(ref b) = bfx {
                let bm: u32 = 1; // D2D1_BORDER_MODE_HARD
                let opt: u32 = 0; // D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED
                unsafe {
                    let _ = b.SetValue(
                        D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                        D2D1_PROPERTY_TYPE_ENUM,
                        std::slice::from_raw_parts(&bm as *const u32 as *const u8, 4),
                    );
                    let _ = b.SetValue(
                        D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                        D2D1_PROPERTY_TYPE_ENUM,
                        std::slice::from_raw_parts(&opt as *const u32 as *const u8, 4),
                    );
                }
            }
            let sfx = unsafe { dc.CreateEffect(&CLSID_D2D1Saturation) }.ok();
            (Some(dc), bfx, sfx)
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    let brushes = build_brushes(target, params)?;
    Ok(LiveCache {
        width: pixel.width,
        height: pixel.height,
        dpi,
        cpu_only,
        brush_key,
        puppet_rt,
        blur_rt,
        blur_brush,
        base_brush_xf: Matrix3x2::identity(),
        blur_dc,
        blur_effect,
        sat_effect,
        brushes,
        has_valid_frame: false,
    })
}

fn build_cache(
    target: &ID2D1RenderTarget,
    path: &str,
    pixel: D2D_SIZE_U,
    dpi: u32,
    params: GlassParams,
    bitmap_key: u64,
    brush_key: u64,
) -> Result<Cache, ()> {
    if pixel.width == 0 || pixel.height == 0 || path.trim().is_empty() {
        return Err(());
    }
    let scale = if params.sigma < 1.5 {
        (960.0 / pixel.width.max(1) as f32)
            .min(640.0 / pixel.height.max(1) as f32)
            .min(1.0)
    } else {
        (480.0 / pixel.width.max(1) as f32)
            .min(320.0 / pixel.height.max(1) as f32)
            .min(0.25)
    };
    let bw = ((pixel.width as f32 * scale).round() as u32).clamp(64, pixel.width);
    let bh = ((pixel.height as f32 * scale).round() as u32).clamp(64, pixel.height);
    let mut pixels =
        background::load_cover_pixels(path, bw as usize, bh as usize).map_err(|_| ())?;
    let sigma_px = params.sigma * (dpi as f32 / 96.0) * (bw as f32 / pixel.width as f32);
    background::blur_and_saturate(&mut pixels, bw as usize, bh as usize, sigma_px, params.saturation);

    let d2d_format = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: d2d_format,
        dpiX: dpi as f32,
        dpiY: dpi as f32,
    };
    let bitmap = unsafe {
        target.CreateBitmap(
            D2D_SIZE_U {
                width: bw,
                height: bh,
            },
            Some(pixels.as_ptr() as *const core::ffi::c_void),
            bw * 4,
            &props,
        )
    }
    .map_err(|_| ())?;
    let brushes = build_brushes(target, params)?;
    Ok(Cache {
        bitmap_key,
        brush_key,
        width: pixel.width,
        height: pixel.height,
        dpi,
        path: path.to_owned(),
        bitmap,
        brushes,
    })
}

/// Computes `base_brush_xf * inverse(target_xf)` so a window-space `ID2D1BitmapBrush` stays
/// aligned to screen pixels even when `target` has a scroll translation or modal scale transform.
fn compose_window_aligned_brush_transform(
    base_brush_xf: Matrix3x2,
    target_xf: Matrix3x2,
) -> Matrix3x2 {
    let det = target_xf.M11 * target_xf.M22 - target_xf.M12 * target_xf.M21;
    if det.abs() < 1e-6 {
        return base_brush_xf;
    }
    let inv_det = 1.0 / det;
    let inv = Matrix3x2 {
        M11: target_xf.M22 * inv_det,
        M12: -target_xf.M12 * inv_det,
        M21: -target_xf.M21 * inv_det,
        M22: target_xf.M11 * inv_det,
        M31: (target_xf.M21 * target_xf.M32 - target_xf.M22 * target_xf.M31) * inv_det,
        M32: (target_xf.M12 * target_xf.M31 - target_xf.M11 * target_xf.M32) * inv_det,
    };
    Matrix3x2 {
        M11: base_brush_xf.M11 * inv.M11 + base_brush_xf.M12 * inv.M21,
        M12: base_brush_xf.M11 * inv.M12 + base_brush_xf.M12 * inv.M22,
        M21: base_brush_xf.M21 * inv.M11 + base_brush_xf.M22 * inv.M21,
        M22: base_brush_xf.M21 * inv.M12 + base_brush_xf.M22 * inv.M22,
        M31: base_brush_xf.M31 * inv.M11 + base_brush_xf.M32 * inv.M21 + inv.M31,
        M32: base_brush_xf.M31 * inv.M12 + base_brush_xf.M32 * inv.M22 + inv.M32,
    }
}

#[cfg(test)]
mod tests {
    use super::compose_window_aligned_brush_transform;
    use windows::Foundation::Numerics::Matrix3x2;

    #[test]
    fn window_aligned_brush_cancels_scroll_translation_and_scale() {
        let base = Matrix3x2 {
            M11: 2.0,
            M12: 0.0,
            M21: 0.0,
            M22: 2.0,
            M31: 0.0,
            M32: 0.0,
        };
        let scroll = Matrix3x2::translation(0.0, -1100.0);
        let xf = compose_window_aligned_brush_transform(base, scroll);
        assert!((xf.M11 - 2.0).abs() < 1e-4);
        assert!((xf.M22 - 2.0).abs() < 1e-4);
        assert!((xf.M31 - 0.0).abs() < 1e-4);
        assert!((xf.M32 - 1100.0).abs() < 1e-4);

        let scale = Matrix3x2 {
            M11: 0.5,
            M12: 0.0,
            M21: 0.0,
            M22: 0.5,
            M31: 100.0,
            M32: 50.0,
        };
        let xf2 = compose_window_aligned_brush_transform(base, scale);
        assert!((xf2.M11 - 4.0).abs() < 1e-4);
        assert!((xf2.M31 - -200.0).abs() < 1e-4);
        assert!((xf2.M32 - -100.0).abs() < 1e-4);
    }
}
