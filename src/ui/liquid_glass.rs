//! Cached Liquid Glass material for the settings cards.
//!
//! The optional background image is center-cropped to the client, blurred (three separable box
//! passes approximating the requested 8–35 DIP Gaussian), saturated and cached as one Direct2D
//! bitmap. Each settings card is painted with the cached backdrop, a translucent dark tint and a
//! diagonal specular rim light; the bitmap is only rebuilt when the strength, client size or
//! background path changes — never per frame.

use std::cell::RefCell;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1GradientStopCollection, ID2D1LinearGradientBrush, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::ui::background::{self, GlassParams};

struct Cache {
    params_key: u64,
    width: u32,
    height: u32,
    dpi: u32,
    path: String,
    bitmap: ID2D1Bitmap,
    tint: ID2D1SolidColorBrush,
    scrim: ID2D1SolidColorBrush,
    rim: ID2D1LinearGradientBrush,
    highlight: ID2D1SolidColorBrush,
}

struct State {
    active: bool,
    global_mode: bool,
    strength: f32,
    params: GlassParams,
    path: String,
    cards: Vec<D2D_RECT_F>,
    cache: Option<Cache>,
}

impl State {
    fn new() -> Self {
        Self {
            active: false,
            global_mode: false,
            strength: 0.0,
            params: background::glass_params(0.5),
            path: String::new(),
            cards: Vec::new(),
            cache: None,
        }
    }
}

/// Owns the card list for the current settings frame and the cached blurred backdrop.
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

    /// Starts a global Liquid Glass frame covering ALL tabs, cards, and sidebar.
    pub fn begin_global(&self, active: bool, params: GlassParams, path: &str) {
        let mut st = self.state.borrow_mut();
        st.active = active && !path.trim().is_empty();
        st.global_mode = st.active;
        st.params = params;
        if st.path != path {
            st.path = path.to_owned();
            st.cache = None;
        }
        st.cards.clear();
    }

    /// Starts a settings frame: records the visible card rectangles and the active material.
    pub fn begin(&self, active: bool, strength: f32, path: &str, cards: Vec<D2D_RECT_F>) {
        let mut st = self.state.borrow_mut();
        st.active = active && !path.trim().is_empty() && strength > 0.01;
        st.global_mode = false;
        st.strength = strength.clamp(0.0, 1.0);
        st.params = background::glass_params(st.strength);
        if st.path != path {
            st.path = path.to_owned();
            st.cache = None;
        }
        st.cards = if st.active { cards } else { Vec::new() };
    }

    /// Ends a settings frame so later pages cannot accidentally hit a card rectangle.
    pub fn end(&self) {
        let mut st = self.state.borrow_mut();
        st.active = false;
        st.global_mode = false;
        st.cards.clear();
    }

    /// Drops the cached bitmap (device loss / background change).
    pub fn invalidate(&self) {
        self.state.borrow_mut().cache = None;
    }

    /// Paints the blurred backdrop once for the settings content column.
    pub fn draw_backdrop(&self, target: &ID2D1RenderTarget, dpi: u32) -> bool {
        let mut st = self.state.borrow_mut();
        if !st.active {
            return false;
        }
        self.ensure_cache(&mut st, target, dpi);
        let Some(cache) = st.cache.as_ref() else {
            return false;
        };
        // SAFETY: both objects belong to the live render target.
        unsafe {
            target.DrawBitmap(
                &cache.bitmap,
                None,
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            // Page-level scrim keeps the Fluent text readable over bright wallpapers.
            let size = target.GetSize();
            let full = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: size.width,
                bottom: size.height,
            };
            target.FillRectangle(&full, &cache.scrim);
        };
        true
    }

    /// Draws the tint + rim light for any card/surface (global mode) or a registered settings card.
    /// Returns `false` when the material is unavailable so the caller uses the solid fill.
    pub fn draw_card(&self, target: &ID2D1RenderTarget, rect: D2D_RECT_F, dpi: u32) -> bool {
        self.draw_surface(target, rect, crate::ui::theme::RADIUS_MD, dpi)
    }

    /// Draws the tint + rim light for any rounded surface with custom corner `radius`.
    pub fn draw_surface(
        &self,
        target: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        radius: f32,
        dpi: u32,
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
        self.ensure_cache(&mut st, target, dpi);
        let Some(cache) = st.cache.as_ref() else {
            return false;
        };
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: the cache brushes belong to this render target.
        unsafe {
            target.FillRoundedRectangle(&rr, &cache.tint);
            cache.rim.SetStartPoint(D2D_POINT_2F {
                x: rect.left,
                y: rect.top,
            });
            cache.rim.SetEndPoint(D2D_POINT_2F {
                x: rect.right,
                y: rect.bottom,
            });
            target.DrawRoundedRectangle(&rr, &cache.rim, 1.2, None);
            // Subtle top inner highlight for glass thickness/refraction.
            target.DrawLine(
                D2D_POINT_2F {
                    x: rect.left + radius,
                    y: rect.top + 1.0,
                },
                D2D_POINT_2F {
                    x: rect.right - radius,
                    y: rect.top + 1.0,
                },
                &cache.highlight,
                1.0,
                None,
            );
        }
        true
    }

    fn ensure_cache(&self, st: &mut State, target: &ID2D1RenderTarget, dpi: u32) {
        let params = st.params;
        let pixel = unsafe { target.GetPixelSize() };
        let q_key: u64 = (((params.sigma * 10.0).round() as u64) & 0xFFFF)
            | ((((params.tint_alpha * 100.0).round() as u64) & 0xFF) << 16)
            | ((((params.rim_alpha * 100.0).round() as u64) & 0xFF) << 24)
            | ((((params.saturation * 100.0).round() as u64) & 0xFF) << 32)
            | ((((params.surface_alpha * 100.0).round() as u64) & 0xFF) << 40);
        let rebuild = match st.cache.as_ref() {
            Some(cache) => {
                cache.params_key != q_key
                    || cache.width != pixel.width
                    || cache.height != pixel.height
                    || cache.dpi != dpi
                    || cache.path != st.path
            }
            None => true,
        };
        if rebuild {
            st.cache = build_cache(target, &st.path, pixel, dpi, params, q_key).ok();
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

fn build_cache(
    target: &ID2D1RenderTarget,
    path: &str,
    pixel: D2D_SIZE_U,
    dpi: u32,
    params: GlassParams,
    params_key: u64,
) -> Result<Cache, ()> {
    if pixel.width == 0 || pixel.height == 0 || path.trim().is_empty() {
        return Err(());
    }
    let (w, h) = (pixel.width as usize, pixel.height as usize);
    let mut pixels = background::load_cover_pixels(path, w, h).map_err(|_| ())?;
    // Sigma is specified in DIPs; the bitmap is in pixels.
    let sigma_px = params.sigma * dpi as f32 / 96.0;
    background::blur_and_saturate(&mut pixels, w, h, sigma_px, params.saturation);

    let d2d_format = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: d2d_format,
        dpiX: dpi as f32,
        dpiY: dpi as f32,
    };
    // SAFETY: the pixel buffer is exactly `pitch * height` bytes and outlives the call.
    let bitmap = unsafe {
        target.CreateBitmap(
            pixel,
            Some(pixels.as_ptr() as *const core::ffi::c_void),
            pixel.width * 4,
            &props,
        )
    }
    .map_err(|_| ())?;
    let tint = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.08,
                g: 0.08,
                b: 0.08,
                a: params.tint_alpha,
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
                a: 0.18,
            },
            None,
        )
    }
    .map_err(|_| ())?;
    let scrim = unsafe {
        target.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.22 + 0.20 * (params.tint_alpha - 0.20) / 0.45,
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
    Ok(Cache {
        params_key,
        width: pixel.width,
        height: pixel.height,
        dpi,
        path: path.to_owned(),
        bitmap,
        tint,
        scrim,
        rim,
        highlight,
    })
}
