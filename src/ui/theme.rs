//! SuperCopy UI theme tokens ??faithful port of `src/ui/Theme.h`.
//!
//! Normative source: `docs/ui-redesign/02-design-system.md` section 2. Every color, type size,
//! spacing, radius, stroke, elevation and motion value the renderer or the layout uses comes from
//! this module, so drawing code has no ad-hoc literals (contract principle 4).
//!
//! The C++ `D2D1_RECT_F` is called `D2D_RECT_F` in the `windows` crate; the port uses that name
//! everywhere while keeping the same field layout (`left/top/right/bottom`).

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_3DSHADOW, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_WINDOW, COLOR_WINDOWFRAME, COLOR_WINDOWTEXT, SYS_COLOR_INDEX,
};

// ---------------------------------------------------------------------------------------------
// Color (contract 2.1)
// ---------------------------------------------------------------------------------------------

/// sRGB `0xRRGGBB` plus an alpha for the elevation/scrim tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    /// Packed `0xRRGGBB`.
    pub rgb: u32,
    /// Straight alpha, `0.0..=1.0`.
    pub alpha: f32,
}

impl Color {
    /// Builds a color from a packed `0xRRGGBB` value and an alpha.
    pub const fn new(rgb: u32, alpha: f32) -> Self {
        Self {
            rgb: rgb & 0x00FF_FFFF,
            alpha,
        }
    }
}

/// Convenience constructor mirroring `theme::Rgb` in C++.
pub const fn rgb(rgb: u32, alpha: f32) -> Color {
    Color::new(rgb, alpha)
}

/// Transparent color (used for empty/disabled surfaces).
pub const K_TRANSPARENT: Color = rgb(0x000000, 0.0);

// Light palette ??the only palette v1 selects (2.8 keeps dark as reserved slots).
/// Window background.
pub const K_CANVAS: Color = rgb(0xF3F3F3, 1.0);
/// Card/panel surface.
pub const K_SURFACE: Color = rgb(0xFFFFFF, 1.0);
/// Raised surface (dialogs/menus).
pub const K_SURFACE_RAISED: Color = rgb(0xFFFFFF, 1.0);
/// Sunken surface (text fields, progress track wells).
pub const K_SURFACE_SUNKEN: Color = rgb(0xEDEDED, 1.0);
/// Hover surface.
pub const K_SURFACE_HOVER: Color = rgb(0xF7F7F7, 1.0);
/// Subtle divider/border.
pub const K_BORDER_SUBTLE: Color = rgb(0xE1E1E1, 1.0);
/// Control border.
pub const K_BORDER_CONTROL: Color = rgb(0x808080, 1.0);
/// Primary text.
pub const K_TEXT_PRIMARY: Color = rgb(0x1B1B1B, 1.0);
/// Secondary text.
pub const K_TEXT_SECONDARY: Color = rgb(0x5C5C5C, 1.0);
/// Tertiary text.
pub const K_TEXT_TERTIARY: Color = rgb(0x666666, 1.0);
/// Disabled text.
pub const K_TEXT_DISABLED: Color = rgb(0xA6A6A6, 1.0);
/// Text on an accent fill.
pub const K_TEXT_ON_ACCENT: Color = rgb(0xFFFFFF, 1.0);
/// Accent.
pub const K_ACCENT: Color = rgb(0x0F6CBD, 1.0);
/// Accent hover.
pub const K_ACCENT_HOVER: Color = rgb(0x115EA3, 1.0);
/// Accent pressed.
pub const K_ACCENT_PRESSED: Color = rgb(0x0C3B5E, 1.0);
/// Accent-tinted surface.
pub const K_ACCENT_SUBTLE: Color = rgb(0xE5F1FB, 1.0);
/// Success.
pub const K_SUCCESS: Color = rgb(0x107C10, 1.0);
/// Warning.
pub const K_WARNING: Color = rgb(0x9D5D00, 1.0);
/// Folder fill (softened warm amber in light mode).
pub const K_FOLDER_FILL: Color = rgb(0xC99224, 1.0);
/// Video file badge accent.
pub const K_BADGE_VIDEO: Color = rgb(0x881798, 1.0);
/// Archive file badge accent.
pub const K_BADGE_ARCHIVE: Color = rgb(0xB85C00, 1.0);
/// Disk image badge accent.
pub const K_BADGE_DISK: Color = rgb(0x0078D4, 1.0);
/// Document badge accent.
pub const K_BADGE_DOC: Color = rgb(0x107C10, 1.0);
/// Danger.
pub const K_DANGER: Color = rgb(0xC42B1C, 1.0);
/// Danger hover.
pub const K_DANGER_HOVER: Color = rgb(0xA4262C, 1.0);
/// Danger pressed.
pub const K_DANGER_PRESSED: Color = rgb(0x8E1F1F, 1.0);
/// Selection fill.
pub const K_SELECTION: Color = rgb(0xCCE4F7, 1.0);
/// Text on a selection fill.
pub const K_SELECTION_TEXT: Color = rgb(0x1B1B1B, 1.0);
/// Progress track.
pub const K_PROGRESS_TRACK: Color = rgb(0xE1E1E1, 1.0);
/// Progress fill.
pub const K_PROGRESS_FILL: Color = rgb(0x0F6CBD, 1.0);
/// Progress fill while paused.
pub const K_PROGRESS_PAUSED: Color = rgb(0x9D5D00, 1.0);
/// Outer focus ring.
pub const K_FOCUS_OUTER: Color = rgb(0x000000, 1.0);
/// Inner focus ring.
pub const K_FOCUS_INNER: Color = rgb(0xFFFFFF, 1.0);
/// Elevation 1 shadow.
pub const K_SHADOW: Color = rgb(0x000000, 0.10);
/// Elevation 2 shadow.
pub const K_SHADOW_STRONG: Color = rgb(0x000000, 0.12);
/// Modal scrim.
pub const K_SCRIM: Color = rgb(0x000000, 0.40);

// Fluent additions for modern UI redesign
pub const K_FLUENT_ACCENT: Color = rgb(0x005FB8, 1.0);
pub const K_FLUENT_ACCENT_HOVER: Color = rgb(0x0067C0, 1.0);
pub const K_FLUENT_ACCENT_PRESSED: Color = rgb(0x004E98, 1.0);
pub const K_FLUENT_SIDEBAR_BG: Color = rgb(0xEBEBEB, 1.0);
pub const K_FLUENT_SIDEBAR_ACTIVE: Color = rgb(0xD9D9D9, 1.0);
pub const K_FLUENT_FOLDER_TAB: Color = rgb(0xFFB900, 1.0);
pub const K_FLUENT_FOLDER_BODY: Color = rgb(0xFFC83B, 1.0);
pub const K_FLUENT_FOLDER_BACK: Color = rgb(0xE09500, 1.0);
pub const K_FLUENT_CHART_STROKE: Color = rgb(0x005FB8, 1.0);
pub const K_FLUENT_CHART_FILL: Color = rgb(0x005FB8, 0.14);
pub const K_FLUENT_SUCCESS: Color = rgb(0x107C10, 1.0);
pub const K_STARTUP_BG_TOP_LEFT: Color = rgb(0xECEFFF, 1.0);
pub const K_STARTUP_BG_TOP_RIGHT: Color = rgb(0xF0CBF9, 1.0);
pub const K_STARTUP_BG_BOTTOM_RIGHT: Color = rgb(0xFDF1FB, 1.0);
pub const K_STARTUP_BG_CENTER: Color = rgb(0xECF5FF, 1.0);

// Fluent shell geometry (DIPs). The window draws its own caption, so these also define the
// non-client hit-test strips in `MainWindow::on_nc_hit_test`.
/// Height of the self-drawn caption/search row.
pub const K_FLUENT_TITLE_BAR_HEIGHT: f32 = 48.0;
/// Width of one caption button (minimize / maximize / close).
pub const K_FLUENT_CAPTION_WIDTH: f32 = 46.0;
/// Reserved height of the status footer.
pub const K_FLUENT_FOOTER_HEIGHT: f32 = 40.0;
/// Height of the "Queue" section header row.
pub const K_FLUENT_QUEUE_HEADER_HEIGHT: f32 = 26.0;
/// Height of one queued transfer row.
pub const K_FLUENT_QUEUE_ROW_HEIGHT: f32 = 56.0;
/// Smallest active-transfer card the internal layout can still serve.
pub const K_FLUENT_CARD_MIN_HEIGHT: f32 = 214.0;
/// Largest active-transfer card (the design's 340-DIP card, with headroom).
pub const K_FLUENT_CARD_MAX_HEIGHT: f32 = 360.0;
/// Header row of the composer page (title + close), above the translated legacy layout.
pub const K_FLUENT_COMPOSER_HEADER_HEIGHT: f32 = 44.0;

/// Dark palette ??reserved slots only (v1 never selects them from the system).
pub mod dark {
    use super::{rgb, Color};

    /// Dark window background.
    pub const K_CANVAS: Color = rgb(0x1F1F1F, 1.0);
    /// Dark surface.
    pub const K_SURFACE: Color = rgb(0x2B2B2B, 1.0);
    /// Dark raised surface.
    pub const K_SURFACE_RAISED: Color = rgb(0x323232, 1.0);
    /// Dark sunken surface.
    pub const K_SURFACE_SUNKEN: Color = rgb(0x181818, 1.0);
    /// Dark hover surface.
    pub const K_SURFACE_HOVER: Color = rgb(0x383838, 1.0);
    /// Dark subtle border.
    pub const K_BORDER_SUBTLE: Color = rgb(0x3D3D3D, 1.0);
    /// Dark control border.
    pub const K_BORDER_CONTROL: Color = rgb(0x8C8C8C, 1.0);
    /// Dark primary text.
    pub const K_TEXT_PRIMARY: Color = rgb(0xFFFFFF, 1.0);
    /// Dark secondary text.
    pub const K_TEXT_SECONDARY: Color = rgb(0xC7C7C7, 1.0);
    /// Dark tertiary text.
    pub const K_TEXT_TERTIARY: Color = rgb(0xA0A0A0, 1.0);
    /// Dark disabled text.
    pub const K_TEXT_DISABLED: Color = rgb(0x8E8E8E, 1.0);
    /// Dark text on accent.
    pub const K_TEXT_ON_ACCENT: Color = rgb(0x000000, 1.0);
    /// Dark accent.
    pub const K_ACCENT: Color = rgb(0x4CC2FF, 1.0);
    /// Dark accent hover.
    pub const K_ACCENT_HOVER: Color = rgb(0x6FD0FF, 1.0);
    /// Dark accent pressed.
    pub const K_ACCENT_PRESSED: Color = rgb(0x2A9FD8, 1.0);
    /// Dark accent subtle.
    pub const K_ACCENT_SUBTLE: Color = rgb(0x1B3A4B, 1.0);
    /// Dark success.
    pub const K_SUCCESS: Color = rgb(0x6CCB5F, 1.0);
    /// Dark warning.
    pub const K_WARNING: Color = rgb(0xFCE100, 1.0);
    /// Dark folder fill (desaturated warm amber for dark-mode comfort).
    pub const K_FOLDER_FILL: Color = rgb(0xD6A64E, 1.0);
    /// Dark video badge accent.
    pub const K_BADGE_VIDEO: Color = rgb(0xC586C0, 1.0);
    /// Dark archive badge accent.
    pub const K_BADGE_ARCHIVE: Color = rgb(0xE29A52, 1.0);
    /// Dark disk image badge accent.
    pub const K_BADGE_DISK: Color = rgb(0x56B6F6, 1.0);
    /// Dark document badge accent.
    pub const K_BADGE_DOC: Color = rgb(0x6CCB5F, 1.0);
    /// Dark danger.
    pub const K_DANGER: Color = rgb(0xFF99A4, 1.0);
    /// Dark danger hover.
    pub const K_DANGER_HOVER: Color = rgb(0xFFB3BC, 1.0);
    /// Dark danger pressed.
    pub const K_DANGER_PRESSED: Color = rgb(0xE06C78, 1.0);
    /// Dark selection.
    pub const K_SELECTION: Color = rgb(0x264F78, 1.0);
    /// Dark selection text.
    pub const K_SELECTION_TEXT: Color = rgb(0xFFFFFF, 1.0);
    /// Dark progress track.
    pub const K_PROGRESS_TRACK: Color = rgb(0x3D3D3D, 1.0);
    /// Dark progress fill.
    pub const K_PROGRESS_FILL: Color = rgb(0x4CC2FF, 1.0);
    /// Dark paused progress fill.
    pub const K_PROGRESS_PAUSED: Color = rgb(0xFCE100, 1.0);
    /// Dark outer focus ring.
    pub const K_FOCUS_OUTER: Color = rgb(0xFFFFFF, 1.0);
    /// Dark inner focus ring.
    pub const K_FOCUS_INNER: Color = rgb(0x000000, 1.0);
    /// Dark elevation 1 shadow.
    pub const K_SHADOW: Color = rgb(0x000000, 0.35);
    /// Dark elevation 2 shadow.
    pub const K_SHADOW_STRONG: Color = rgb(0x000000, 0.45);
    /// Dark modal scrim.
    pub const K_SCRIM: Color = rgb(0x000000, 0.60);
    /// Dark transparent.
    pub const K_TRANSPARENT: Color = rgb(0x000000, 0.0);
}

/// Semantic accessor used by the renderer instead of hard-coded RGB values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ColorToken {
    /// Window background.
    Canvas = 0,
    /// Card/panel surface.
    Surface,
    /// Raised surface.
    SurfaceRaised,
    /// Sunken surface.
    SurfaceSunken,
    /// Hover surface.
    SurfaceHover,
    /// Subtle border.
    BorderSubtle,
    /// Control border.
    BorderControl,
    /// Primary text.
    TextPrimary,
    /// Secondary text.
    TextSecondary,
    /// Tertiary text.
    TextTertiary,
    /// Disabled text.
    TextDisabled,
    /// Text on accent.
    TextOnAccent,
    /// Accent.
    Accent,
    /// Accent hover.
    AccentHover,
    /// Accent pressed.
    AccentPressed,
    /// Accent subtle.
    AccentSubtle,
    /// Success.
    Success,
    /// Warning.
    Warning,
    /// Danger.
    Danger,
    /// Danger hover.
    DangerHover,
    /// Danger pressed.
    DangerPressed,
    /// Selection.
    Selection,
    /// Selection text.
    SelectionText,
    /// Progress track.
    ProgressTrack,
    /// Progress fill.
    ProgressFill,
    /// Paused progress fill.
    ProgressPaused,
    /// Outer focus ring.
    FocusOuter,
    /// Inner focus ring.
    FocusInner,
    /// Elevation 1 shadow.
    Shadow,
    /// Elevation 2 shadow.
    ShadowStrong,
    /// Modal scrim.
    Scrim,
    /// Transparent.
    Transparent,
    /// Softened folder icon fill.
    FolderFill,
    /// Video file badge color.
    BadgeVideo,
    /// Archive file badge color.
    BadgeArchive,
    /// Disk image file badge color.
    BadgeDisk,
    /// Document file badge color.
    BadgeDoc,
    /// Isolated sidebar background (never bleeds into text inputs, dropdowns, or footer).
    SidebarBackground,
    /// WCAG AA primary text color paired against `SidebarBackground`.
    SidebarTextPrimary,
    /// WCAG AA secondary text color paired against `SidebarBackground`.
    SidebarTextSecondary,
    /// WCAG AA primary text color paired against `Surface` (cards).
    CardTextPrimary,
    /// WCAG AA secondary text color paired against `Surface` (cards).
    CardTextSecondary,
    /// WCAG AA primary text color paired against `Canvas`.
    CanvasTextPrimary,
    /// WCAG AA secondary text color paired against `Canvas`.
    CanvasTextSecondary,
    /// Sentinel (not a color slot); equals the palette length.
    Count,
}

/// Number of real color tokens (the `Count` sentinel is not a slot).
pub const COLOR_TOKEN_COUNT: usize = ColorToken::Count as usize;

/// Maps a token to its palette index (identity cast, kept for readability/parity).
pub const fn token_index(token: ColorToken) -> usize {
    token as usize
}

/// A complete semantic palette indexed by [`ColorToken`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// One color per token, in `ColorToken` order.
    pub colors: [Color; COLOR_TOKEN_COUNT],
}

/// The shipped light palette.
pub const fn make_light_palette() -> Palette {
    let mut colors = [K_TRANSPARENT; COLOR_TOKEN_COUNT];
    colors[ColorToken::Canvas as usize] = K_CANVAS;
    colors[ColorToken::Surface as usize] = K_SURFACE;
    colors[ColorToken::SurfaceRaised as usize] = K_SURFACE_RAISED;
    colors[ColorToken::SurfaceSunken as usize] = K_SURFACE_SUNKEN;
    colors[ColorToken::SurfaceHover as usize] = K_SURFACE_HOVER;
    colors[ColorToken::BorderSubtle as usize] = K_BORDER_SUBTLE;
    colors[ColorToken::BorderControl as usize] = K_BORDER_CONTROL;
    colors[ColorToken::TextPrimary as usize] = K_TEXT_PRIMARY;
    colors[ColorToken::TextSecondary as usize] = K_TEXT_SECONDARY;
    colors[ColorToken::TextTertiary as usize] = K_TEXT_TERTIARY;
    colors[ColorToken::TextDisabled as usize] = K_TEXT_DISABLED;
    colors[ColorToken::TextOnAccent as usize] = K_TEXT_ON_ACCENT;
    colors[ColorToken::Accent as usize] = K_ACCENT;
    colors[ColorToken::AccentHover as usize] = K_ACCENT_HOVER;
    colors[ColorToken::AccentPressed as usize] = K_ACCENT_PRESSED;
    colors[ColorToken::AccentSubtle as usize] = K_ACCENT_SUBTLE;
    colors[ColorToken::Success as usize] = K_SUCCESS;
    colors[ColorToken::Warning as usize] = K_WARNING;
    colors[ColorToken::Danger as usize] = K_DANGER;
    colors[ColorToken::DangerHover as usize] = K_DANGER_HOVER;
    colors[ColorToken::DangerPressed as usize] = K_DANGER_PRESSED;
    colors[ColorToken::Selection as usize] = K_SELECTION;
    colors[ColorToken::SelectionText as usize] = K_SELECTION_TEXT;
    colors[ColorToken::ProgressTrack as usize] = K_PROGRESS_TRACK;
    colors[ColorToken::ProgressFill as usize] = K_PROGRESS_FILL;
    colors[ColorToken::ProgressPaused as usize] = K_PROGRESS_PAUSED;
    colors[ColorToken::FocusOuter as usize] = K_FOCUS_OUTER;
    colors[ColorToken::FocusInner as usize] = K_FOCUS_INNER;
    colors[ColorToken::Shadow as usize] = K_SHADOW;
    colors[ColorToken::ShadowStrong as usize] = K_SHADOW_STRONG;
    colors[ColorToken::Scrim as usize] = K_SCRIM;
    colors[ColorToken::Transparent as usize] = K_TRANSPARENT;
    colors[ColorToken::FolderFill as usize] = K_FOLDER_FILL;
    colors[ColorToken::BadgeVideo as usize] = K_BADGE_VIDEO;
    colors[ColorToken::BadgeArchive as usize] = K_BADGE_ARCHIVE;
    colors[ColorToken::BadgeDisk as usize] = K_BADGE_DISK;
    colors[ColorToken::BadgeDoc as usize] = K_BADGE_DOC;
    colors[ColorToken::SidebarBackground as usize] = K_FLUENT_SIDEBAR_BG;
    colors[ColorToken::SidebarTextPrimary as usize] = K_TEXT_PRIMARY;
    colors[ColorToken::SidebarTextSecondary as usize] = K_TEXT_SECONDARY;
    colors[ColorToken::CardTextPrimary as usize] = K_TEXT_PRIMARY;
    colors[ColorToken::CardTextSecondary as usize] = K_TEXT_SECONDARY;
    colors[ColorToken::CanvasTextPrimary as usize] = K_TEXT_PRIMARY;
    colors[ColorToken::CanvasTextSecondary as usize] = K_TEXT_SECONDARY;
    Palette { colors }
}

/// The reserved dark palette.
pub const fn make_dark_palette() -> Palette {
    let mut colors = [K_TRANSPARENT; COLOR_TOKEN_COUNT];
    colors[ColorToken::Canvas as usize] = dark::K_CANVAS;
    colors[ColorToken::Surface as usize] = dark::K_SURFACE;
    colors[ColorToken::SurfaceRaised as usize] = dark::K_SURFACE_RAISED;
    colors[ColorToken::SurfaceSunken as usize] = dark::K_SURFACE_SUNKEN;
    colors[ColorToken::SurfaceHover as usize] = dark::K_SURFACE_HOVER;
    colors[ColorToken::BorderSubtle as usize] = dark::K_BORDER_SUBTLE;
    colors[ColorToken::BorderControl as usize] = dark::K_BORDER_CONTROL;
    colors[ColorToken::TextPrimary as usize] = dark::K_TEXT_PRIMARY;
    colors[ColorToken::TextSecondary as usize] = dark::K_TEXT_SECONDARY;
    colors[ColorToken::TextTertiary as usize] = dark::K_TEXT_TERTIARY;
    colors[ColorToken::TextDisabled as usize] = dark::K_TEXT_DISABLED;
    colors[ColorToken::TextOnAccent as usize] = dark::K_TEXT_ON_ACCENT;
    colors[ColorToken::Accent as usize] = dark::K_ACCENT;
    colors[ColorToken::AccentHover as usize] = dark::K_ACCENT_HOVER;
    colors[ColorToken::AccentPressed as usize] = dark::K_ACCENT_PRESSED;
    colors[ColorToken::AccentSubtle as usize] = dark::K_ACCENT_SUBTLE;
    colors[ColorToken::Success as usize] = dark::K_SUCCESS;
    colors[ColorToken::Warning as usize] = dark::K_WARNING;
    colors[ColorToken::Danger as usize] = dark::K_DANGER;
    colors[ColorToken::DangerHover as usize] = dark::K_DANGER_HOVER;
    colors[ColorToken::DangerPressed as usize] = dark::K_DANGER_PRESSED;
    colors[ColorToken::Selection as usize] = dark::K_SELECTION;
    colors[ColorToken::SelectionText as usize] = dark::K_SELECTION_TEXT;
    colors[ColorToken::ProgressTrack as usize] = dark::K_PROGRESS_TRACK;
    colors[ColorToken::ProgressFill as usize] = dark::K_PROGRESS_FILL;
    colors[ColorToken::ProgressPaused as usize] = dark::K_PROGRESS_PAUSED;
    colors[ColorToken::FocusOuter as usize] = dark::K_FOCUS_OUTER;
    colors[ColorToken::FocusInner as usize] = dark::K_FOCUS_INNER;
    colors[ColorToken::Shadow as usize] = dark::K_SHADOW;
    colors[ColorToken::ShadowStrong as usize] = dark::K_SHADOW_STRONG;
    colors[ColorToken::Scrim as usize] = dark::K_SCRIM;
    colors[ColorToken::Transparent as usize] = dark::K_TRANSPARENT;
    colors[ColorToken::FolderFill as usize] = dark::K_FOLDER_FILL;
    colors[ColorToken::BadgeVideo as usize] = dark::K_BADGE_VIDEO;
    colors[ColorToken::BadgeArchive as usize] = dark::K_BADGE_ARCHIVE;
    colors[ColorToken::BadgeDisk as usize] = dark::K_BADGE_DISK;
    colors[ColorToken::BadgeDoc as usize] = dark::K_BADGE_DOC;
    colors[ColorToken::SidebarBackground as usize] = dark::K_SURFACE_SUNKEN;
    colors[ColorToken::SidebarTextPrimary as usize] = dark::K_TEXT_PRIMARY;
    colors[ColorToken::SidebarTextSecondary as usize] = dark::K_TEXT_SECONDARY;
    colors[ColorToken::CardTextPrimary as usize] = dark::K_TEXT_PRIMARY;
    colors[ColorToken::CardTextSecondary as usize] = dark::K_TEXT_SECONDARY;
    colors[ColorToken::CanvasTextPrimary as usize] = dark::K_TEXT_PRIMARY;
    colors[ColorToken::CanvasTextSecondary as usize] = dark::K_TEXT_SECONDARY;
    Palette { colors }
}

/// Reads a `COLORREF` system color into a [`Color`].
///
/// A `COLORREF` is `0x00BBGGRR`; the token palette (and the C++ `SystemColor`) uses packed
/// `0xRRGGBB`, so the red and blue bytes are swapped here exactly like
/// `GetRValue()/GetGValue()/GetBValue()` in `Theme.h`.
pub fn system_color(index: SYS_COLOR_INDEX) -> Color {
    // SAFETY: GetSysColor has no preconditions and returns a COLORREF for any index.
    let value = unsafe { GetSysColor(index) } & 0x00FF_FFFF;
    let red = (value & 0x0000_00FF) << 16;
    let green = value & 0x0000_FF00;
    let blue = (value >> 16) & 0x0000_00FF;
    rgb(red | green | blue, 1.0)
}

/// High contrast (contract 5.4): the system palette replaces the light palette. Not dark mode.
pub fn high_contrast_palette() -> Palette {
    let window = system_color(COLOR_WINDOW);
    let window_text = system_color(COLOR_WINDOWTEXT);
    let frame = system_color(COLOR_WINDOWFRAME);
    let highlight = system_color(COLOR_HIGHLIGHT);
    let highlight_text = system_color(COLOR_HIGHLIGHTTEXT);
    let gray_text = system_color(COLOR_GRAYTEXT);
    let shadow_3d = system_color(COLOR_3DSHADOW);

    let mut palette = make_light_palette();
    let mut set = |token: ColorToken, color: Color| {
        palette.colors[token_index(token)] = color;
    };
    set(ColorToken::Canvas, window);
    set(ColorToken::Surface, window);
    set(ColorToken::SurfaceRaised, window);
    set(ColorToken::SurfaceSunken, window);
    set(ColorToken::SurfaceHover, window);
    set(ColorToken::BorderSubtle, frame);
    set(ColorToken::BorderControl, frame);
    set(ColorToken::TextPrimary, window_text);
    set(ColorToken::TextSecondary, window_text);
    set(ColorToken::TextTertiary, window_text);
    set(ColorToken::TextDisabled, gray_text);
    set(ColorToken::TextOnAccent, highlight_text);
    set(ColorToken::Accent, highlight);
    set(ColorToken::AccentHover, highlight);
    set(ColorToken::AccentPressed, highlight);
    set(ColorToken::AccentSubtle, window);
    set(ColorToken::Success, window_text);
    set(ColorToken::Warning, window_text);
    set(ColorToken::Danger, window_text);
    set(ColorToken::DangerHover, highlight);
    set(ColorToken::DangerPressed, highlight);
    set(ColorToken::Selection, highlight);
    set(ColorToken::SelectionText, highlight_text);
    set(ColorToken::ProgressTrack, shadow_3d);
    set(ColorToken::ProgressFill, highlight);
    set(ColorToken::ProgressPaused, highlight);
    set(ColorToken::FocusOuter, highlight);
    set(ColorToken::FocusInner, window);
    set(ColorToken::Shadow, K_TRANSPARENT);
    set(ColorToken::ShadowStrong, K_TRANSPARENT);
    set(ColorToken::Scrim, K_TRANSPARENT);
    set(ColorToken::Transparent, K_TRANSPARENT);
    set(ColorToken::FolderFill, window_text);
    set(ColorToken::BadgeVideo, highlight);
    set(ColorToken::BadgeArchive, window_text);
    set(ColorToken::BadgeDisk, highlight);
    set(ColorToken::BadgeDoc, window_text);
    set(ColorToken::SidebarBackground, window);
    set(ColorToken::SidebarTextPrimary, window_text);
    set(ColorToken::SidebarTextSecondary, window_text);
    set(ColorToken::CardTextPrimary, window_text);
    set(ColorToken::CardTextSecondary, window_text);
    set(ColorToken::CanvasTextPrimary, window_text);
    set(ColorToken::CanvasTextSecondary, window_text);
    palette
}

/// Converts a token color to the Direct2D float color.
pub fn to_d2d1(color: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((color.rgb >> 16) & 0xFF) as f32 / 255.0,
        g: ((color.rgb >> 8) & 0xFF) as f32 / 255.0,
        b: (color.rgb & 0xFF) as f32 / 255.0,
        a: color.alpha,
    }
}

// ---------------------------------------------------------------------------------------------
// Built-in Color Theme Presets & WCAG 2.1 AA Accessible Contrast Engine
// ---------------------------------------------------------------------------------------------

/// Year-round selectable holiday themes with Nano Banana 3D art packs, palettes, and animations.
/// Discriminant / `pack_index()` order matches `assets/seasonal_decor.scpak` (`0..=5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeasonalTheme {
    /// January & February — lacquer crimson/imperial gold palette with swaying lanterns and gold sparks.
    ChineseNewYear,
    /// March & April — pastel spring lavender/mint palette with floating Easter eggs and blossom petals.
    Easter,
    /// Spring (March–May) — cherry blossom rose/blush palette with fluttering sakura petals.
    Sakura,
    /// September & October — midnight indigo & harvest moon gold palette with sky lanterns and jade rabbits.
    MidAutumn,
    /// October — mystic obsidian & pumpkin ember/violet palette with cute ghosts, bats, and pumpkins.
    Halloween,
    /// December — festive pine/crimson palette with drifting snowflakes and twinkling lights.
    Christmas,
}

impl SeasonalTheme {
    /// Canonical index in `assets/seasonal_decor.scpak` (`0..=5`).
    pub const fn pack_index(self) -> usize {
        match self {
            Self::ChineseNewYear => 0,
            Self::Easter => 1,
            Self::Sakura => 2,
            Self::MidAutumn => 3,
            Self::Halloween => 4,
            Self::Christmas => 5,
        }
    }

    /// Canonical persisted preset id in `Settings::color_theme_preset`.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ChineseNewYear => "cny",
            Self::Easter => "easter",
            Self::Sakura => "sakura",
            Self::MidAutumn => "mid_autumn",
            Self::Halloween => "halloween",
            Self::Christmas => "christmas",
        }
    }

    /// Translation key for the localized display name.
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::ChineseNewYear => "settings.style.theme_cny",
            Self::Easter => "settings.style.theme_easter",
            Self::Sakura => "settings.style.theme_sakura",
            Self::MidAutumn => "settings.style.theme_mid_autumn",
            Self::Halloween => "settings.style.theme_halloween",
            Self::Christmas => "settings.style.theme_christmas",
        }
    }

    /// Accent shimmer colors `(primary, secondary)` for branded title highlights and glow accents.
    pub const fn accent_shimmer_colors(self) -> (u32, u32) {
        match self {
            Self::ChineseNewYear => (0xF5C542, 0xE63946),
            Self::Easter => (0xC8A2FF, 0x7CE6C3),
            Self::Sakura => (0xFF9EB5, 0xFFD1DC),
            Self::MidAutumn => (0xF6C453, 0x8BA6FF),
            Self::Halloween => (0xFF8C32, 0xB378FF),
            Self::Christmas => (0xFF5A5F, 0x62D99B),
        }
    }

    /// Parses a preset id into a `SeasonalTheme` if it is a holiday preset.
    pub fn from_preset(preset: &str) -> Option<Self> {
        match preset.trim().to_ascii_lowercase().as_str() {
            "christmas" => Some(Self::Christmas),
            "cny" => Some(Self::ChineseNewYear),
            "easter" => Some(Self::Easter),
            "sakura" => Some(Self::Sakura),
            "mid_autumn" => Some(Self::MidAutumn),
            "halloween" => Some(Self::Halloween),
            _ => None,
        }
    }

    /// Returns `true` when this holiday theme is currently in its traditional calendar season
    /// (used for the `"In Season"` badge and `"auto_seasonal"` resolution — users can still select
    /// any of the 6 holiday themes year-round!).
    pub const fn is_in_season(self, month: u16) -> bool {
        match self {
            Self::ChineseNewYear => month == 1 || month == 2,
            Self::Easter => month == 3 || month == 4,
            Self::Sakura => month == 3 || month == 4 || month == 5,
            Self::MidAutumn => month == 9 || month == 10,
            Self::Halloween => month == 10,
            Self::Christmas => month == 12,
        }
    }

    /// Alias kept for callers checking whether a holiday is in season for `month`.
    pub const fn is_active_in_month(self, month: u16) -> bool {
        self.is_in_season(month)
    }

    /// All 6 holiday themes in canonical pack order.
    pub const ALL: [SeasonalTheme; 6] = [
        Self::ChineseNewYear,
        Self::Easter,
        Self::Sakura,
        Self::MidAutumn,
        Self::Halloween,
        Self::Christmas,
    ];
}

/// Returns the current local 1-based month (`1..=12`), honoring `SUPERCOPY_SEASONAL_MONTH` if set to `1..=12`.
pub fn current_local_month() -> u16 {
    if let Ok(val) = std::env::var("SUPERCOPY_SEASONAL_MONTH") {
        if let Ok(m) = val.trim().parse::<u16>() {
            if (1..=12).contains(&m) {
                return m;
            }
        }
    }
    // SAFETY: `GetLocalTime` is a pure Win32 wall-clock query with no preconditions.
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    st.wMonth.clamp(1, 12)
}

/// Returns the primary holiday theme recommended for `"auto_seasonal"` in `month` (if any).
pub fn auto_seasonal_for_month(month: u16) -> Option<SeasonalTheme> {
    match month {
        1 | 2 => Some(SeasonalTheme::ChineseNewYear),
        3 => Some(SeasonalTheme::Sakura),
        4 => Some(SeasonalTheme::Easter),
        5 => Some(SeasonalTheme::Sakura),
        9 => Some(SeasonalTheme::MidAutumn),
        10 => Some(SeasonalTheme::Halloween),
        12 => Some(SeasonalTheme::Christmas),
        _ => None,
    }
}

/// Returns all holiday themes whose traditional season includes `month`.
pub fn seasonal_themes_for_month(month: u16) -> Vec<SeasonalTheme> {
    SeasonalTheme::ALL
        .iter()
        .copied()
        .filter(|t| t.is_in_season(month))
        .collect()
}

/// Returns all 6 holiday themes (all selectable year-round).
pub fn all_seasonal_themes() -> &'static [SeasonalTheme] {
    &SeasonalTheme::ALL
}

/// Returns the holiday themes visible to the user in pickers:
/// - Default (`easter_egg_unlocked == false`): ONLY the currently in-season holiday surprise(s).
/// - Unlocked (`easter_egg_unlocked == true`): all 6 holiday themes for previewing/mix-and-match.
pub fn visible_seasonal_themes(month: u16, easter_egg_unlocked: bool) -> Vec<SeasonalTheme> {
    if easter_egg_unlocked {
        SeasonalTheme::ALL.to_vec()
    } else {
        seasonal_themes_for_month(month)
    }
}

/// Returns all holiday themes currently in season.
pub fn current_seasonal_themes() -> Vec<SeasonalTheme> {
    seasonal_themes_for_month(current_local_month())
}

/// Resolves the active `SeasonalTheme` for `preset` in `month`.
/// All 6 holiday presets work year-round; `"auto_seasonal"` maps to `auto_seasonal_for_month(month)`.
pub fn active_seasonal_theme_for_month(preset: &str, month: u16) -> Option<SeasonalTheme> {
    if preset.trim().eq_ignore_ascii_case("auto_seasonal") {
        return auto_seasonal_for_month(month);
    }
    SeasonalTheme::from_preset(preset)
}

/// Resolves the active `SeasonalTheme` for `preset` right now (year-round for explicit holiday presets).
pub fn active_seasonal_theme(preset: &str) -> Option<SeasonalTheme> {
    active_seasonal_theme_for_month(preset, current_local_month())
}

/// Resolves the title bar accessory (`hat` + `charm`) theme from `title_accessory_mode` and the
/// active `color_theme_preset`. Supports mix-and-match on ANY theme (e.g. Santa Hat on Dracula!).
pub fn resolve_title_accessory_theme(
    title_accessory_mode: &str,
    color_theme_preset: &str,
) -> Option<SeasonalTheme> {
    match title_accessory_mode.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => None,
        "" | "auto" => active_seasonal_theme(color_theme_preset),
        other => SeasonalTheme::from_preset(other),
    }
}

/// Resolves `preset` for the given `month`: `"auto_seasonal"` expands to the current month's
/// holiday theme (or `"default"` off-season), while explicit holiday presets always stay active.
pub fn effective_color_theme_preset<'a>(preset: &'a str, month: u16) -> &'a str {
    if preset.trim().eq_ignore_ascii_case("auto_seasonal") {
        return auto_seasonal_for_month(month)
            .map(|t| t.id())
            .unwrap_or("default");
    }
    preset
}

/// Concrete 0xRRGGBB colors for one built-in theme preset (shared by `renderer.rs` and `settings_view.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePresetColors {
    pub canvas: u32,
    pub surface: u32,
    pub surface_raised: u32,
    pub sidebar: u32,
    pub border: u32,
    pub accent: u32,
}

/// Formats a packed `0xRRGGBB` value as uppercase `#RRGGBB`.
pub fn rgb_to_hex(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00FF_FFFF)
}

/// Parses `#RRGGBB` into `0xRRGGBB`.
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    raw.trim()
        .strip_prefix('#')
        .filter(|h| h.len() == 6)
        .and_then(|h| u32::from_str_radix(h, 16).ok())
}

/// Returns the canonical colors for any built-in color theme preset (`"default"`, `"nord"`,
/// `"dracula"`, `"catppuccin"`, `"tokyo_night"`, `"rose_pine"`, `"forest"`, `"ocean"`,
/// `"midnight_oled"`, `"solarized"`).
pub fn preset_theme_colors(preset: &str, dark: bool) -> ThemePresetColors {
    match preset.trim().to_ascii_lowercase().as_str() {
        "nord" => ThemePresetColors {
            canvas: 0x2E3440,
            surface: 0x3B4252,
            surface_raised: 0x434C5E,
            sidebar: 0x272C36,
            border: 0x4C566A,
            accent: 0x88C0D0,
        },
        "dracula" => ThemePresetColors {
            canvas: 0x282A36,
            surface: 0x313444,
            surface_raised: 0x3B3F52,
            sidebar: 0x21222C,
            border: 0x44475A,
            accent: 0xBD93F9,
        },
        "catppuccin" => ThemePresetColors {
            canvas: 0x1E1E2E,
            surface: 0x28283D,
            surface_raised: 0x313244,
            sidebar: 0x181825,
            border: 0x45475A,
            accent: 0x89B4FA,
        },
        "tokyo_night" => ThemePresetColors {
            canvas: 0x1A1B26,
            surface: 0x24283B,
            surface_raised: 0x2C3147,
            sidebar: 0x16161E,
            border: 0x3B4261,
            accent: 0x7AA2F7,
        },
        "rose_pine" => ThemePresetColors {
            canvas: 0x191724,
            surface: 0x1F1D2E,
            surface_raised: 0x26233A,
            sidebar: 0x14121D,
            border: 0x403D52,
            accent: 0xEBBCBA,
        },
        "forest" => ThemePresetColors {
            canvas: 0x151D18,
            surface: 0x1E2A22,
            surface_raised: 0x26352B,
            sidebar: 0x101612,
            border: 0x34473B,
            accent: 0x34D399,
        },
        "ocean" => ThemePresetColors {
            canvas: 0x0F172A,
            surface: 0x1E293B,
            surface_raised: 0x263449,
            sidebar: 0x0B1120,
            border: 0x334155,
            accent: 0x38BDF8,
        },
        "midnight_oled" => ThemePresetColors {
            canvas: 0x000000,
            surface: 0x0D0D10,
            surface_raised: 0x16161B,
            sidebar: 0x050507,
            border: 0x27272A,
            accent: 0x0EA5E9,
        },
        "christmas" if dark => ThemePresetColors {
            canvas: 0x0E1A16,
            surface: 0x162621,
            surface_raised: 0x1E332C,
            sidebar: 0x0A1310,
            border: 0x2B463C,
            accent: 0xD9383A,
        },
        "christmas" => ThemePresetColors {
            canvas: 0xF4F8F5,
            surface: 0xFFFFFF,
            surface_raised: 0xF8FBF9,
            sidebar: 0xE7F1EB,
            border: 0xC9DDD2,
            accent: 0xC42B2E,
        },
        "cny" if dark => ThemePresetColors {
            canvas: 0x1B0D0F,
            surface: 0x291417,
            surface_raised: 0x361B1F,
            sidebar: 0x14090B,
            border: 0x4D262B,
            accent: 0xE8B931,
        },
        "cny" => ThemePresetColors {
            canvas: 0xFCF6EE,
            surface: 0xFFFDF9,
            surface_raised: 0xFFF8EC,
            sidebar: 0xF5E7DC,
            border: 0xE6CEBE,
            accent: 0xC81D25,
        },
        "easter" if dark => ThemePresetColors {
            canvas: 0x191726,
            surface: 0x232036,
            surface_raised: 0x2E2A45,
            sidebar: 0x14121F,
            border: 0x3E3859,
            accent: 0xD88CE8,
        },
        "easter" => ThemePresetColors {
            canvas: 0xF7F5FC,
            surface: 0xFFFFFF,
            surface_raised: 0xFAF8FF,
            sidebar: 0xEFEAF8,
            border: 0xDBD2EF,
            accent: 0x8E5CD9,
        },
        "sakura" if dark => ThemePresetColors {
            canvas: 0x1D141B,
            surface: 0x2B1E28,
            surface_raised: 0x362632,
            sidebar: 0x160F15,
            border: 0x4E3647,
            accent: 0xFF8FB1,
        },
        "sakura" => ThemePresetColors {
            canvas: 0xFFF5F8,
            surface: 0xFFFFFF,
            surface_raised: 0xFFF9FB,
            sidebar: 0xF9E8EE,
            border: 0xECCAD7,
            accent: 0xD64B7B,
        },
        "mid_autumn" if dark => ThemePresetColors {
            canvas: 0x111728,
            surface: 0x1A2238,
            surface_raised: 0x222D48,
            sidebar: 0x0C111E,
            border: 0x344366,
            accent: 0xF4C152,
        },
        "mid_autumn" => ThemePresetColors {
            canvas: 0xF5F6FA,
            surface: 0xFFFFFF,
            surface_raised: 0xFAF9F2,
            sidebar: 0xE8ECF6,
            border: 0xCBD3E6,
            accent: 0xB87A14,
        },
        "halloween" if dark => ThemePresetColors {
            canvas: 0x17121E,
            surface: 0x231B2E,
            surface_raised: 0x2E243C,
            sidebar: 0x110D16,
            border: 0x45355B,
            accent: 0xFF852B,
        },
        "halloween" => ThemePresetColors {
            canvas: 0xFAF5F0,
            surface: 0xFFFFFF,
            surface_raised: 0xFFF8F2,
            sidebar: 0xF2E7DF,
            border: 0xDFCCBF,
            accent: 0xCC5500,
        },
        "solarized" => ThemePresetColors {
            canvas: 0x002B36,
            surface: 0x073642,
            surface_raised: 0x0D4250,
            sidebar: 0x00212B,
            border: 0x245361,
            accent: 0x268BD2,
        },
        _ if dark => ThemePresetColors {
            canvas: dark::K_CANVAS.rgb,
            surface: dark::K_SURFACE.rgb,
            surface_raised: dark::K_SURFACE_RAISED.rgb,
            sidebar: dark::K_SURFACE_SUNKEN.rgb,
            border: dark::K_BORDER_SUBTLE.rgb,
            accent: dark::K_ACCENT.rgb,
        },
        _ => ThemePresetColors {
            canvas: K_CANVAS.rgb,
            surface: K_SURFACE.rgb,
            surface_raised: K_SURFACE_RAISED.rgb,
            sidebar: K_FLUENT_SIDEBAR_BG.rgb,
            border: K_BORDER_SUBTLE.rgb,
            accent: K_ACCENT.rgb,
        },
    }
}

/// WCAG 2.1 relative luminance (`0.0` black .. `1.0` white) for an sRGB `0xRRGGBB` color.
pub fn relative_luminance(rgb: u32) -> f32 {
    fn channel(c: u32) -> f32 {
        let s = (c & 0xFF) as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    let r = channel(rgb >> 16);
    let g = channel(rgb >> 8);
    let b = channel(rgb);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2.1 contrast ratio (`1.0` .. `21.0`) between two `0xRRGGBB` colors.
pub fn contrast_ratio(fg: u32, bg: u32) -> f32 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Linearly blends two `0xRRGGBB` colors (`t = 0.0` → `a`, `t = 1.0` → `b`).
pub fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let k = t.clamp(0.0, 1.0);
    let mix_c = |ca: u32, cb: u32| -> u32 {
        let va = (ca & 0xFF) as f32;
        let vb = (cb & 0xFF) as f32;
        (va + (vb - va) * k).round().clamp(0.0, 255.0) as u32
    };
    (mix_c(a >> 16, b >> 16) << 16) | (mix_c(a >> 8, b >> 8) << 8) | mix_c(a, b)
}

/// Computes a WCAG 2.1 AA (`>= 4.5:1`) `(primary_text, secondary_text)` pair for any background.
/// Because `max(contrast(#FFFFFF, bg), contrast(#000000, bg)) >= sqrt(21) ≈ 4.58 > 4.5`, every
/// 24-bit RGB background is mathematically guaranteed to reach WCAG AA readability.
pub fn best_text_pair_on(bg: u32) -> (u32, u32) {
    let white_cr = contrast_ratio(0xFFFFFF, bg);
    let black_cr = contrast_ratio(0x000000, bg);
    let use_light = white_cr >= black_cr;
    let primary = if use_light {
        0xFFFFFF
    } else if contrast_ratio(0x111113, bg) >= 4.5 {
        0x111113
    } else {
        0x000000
    };
    // Try progressively softer secondary shades while strictly preserving >= 4.5:1 AA contrast.
    let target_soft = if use_light { 0xD4D4D8 } else { 0x3F3F46 };
    let secondary = if contrast_ratio(target_soft, bg) >= 4.5 {
        target_soft
    } else {
        let mut best = primary;
        for step in [0.18f32, 0.12, 0.06] {
            let cand = mix_rgb(primary, bg, step);
            if contrast_ratio(cand, bg) >= 4.5 {
                best = cand;
                break;
            }
        }
        best
    };
    (primary, secondary)
}

/// Computes a WCAG 2.1 AA-friendly `(border_control, border_subtle)` pair for any surface.
pub fn best_border_on(bg: u32) -> (u32, u32) {
    let is_dark = relative_luminance(bg) < 0.22;
    let pole = if is_dark { 0xFFFFFF } else { 0x000000 };
    let mut ctrl = mix_rgb(bg, pole, 0.45);
    if contrast_ratio(ctrl, bg) < 3.0 {
        for t in [0.55f32, 0.65, 0.78, 0.90, 1.0] {
            let cand = mix_rgb(bg, pole, t);
            ctrl = cand;
            if contrast_ratio(cand, bg) >= 3.0 {
                break;
            }
        }
    }
    let subtle = mix_rgb(bg, pole, 0.18);
    (ctrl, subtle)
}

/// Derives a clean, legible input/dropdown fill from the active card/canvas color (isolated from sidebar).
pub fn derive_input_surface(card_rgb: u32, canvas_rgb: u32) -> u32 {
    let lum = relative_luminance(card_rgb);
    if lum < 0.22 {
        // Dark or rich card: subtly darken toward canvas/black so input wells stay crisp and distinct.
        mix_rgb(card_rgb, mix_rgb(canvas_rgb, 0x09090B, 0.55), 0.42)
    } else {
        // Light/bright card: clean subtle neutral well.
        mix_rgb(card_rgb, 0xF3F4F6, 0.55)
    }
}

/// Derives a subtle hover fill relative to a surface.
pub fn derive_hover_surface(surface_rgb: u32) -> u32 {
    if relative_luminance(surface_rgb) < 0.22 {
        mix_rgb(surface_rgb, 0xFFFFFF, 0.10)
    } else {
        mix_rgb(surface_rgb, 0x000000, 0.08)
    }
}

/// Derives an elevated/popover surface relative to a card surface.
pub fn derive_raised_surface(surface_rgb: u32) -> u32 {
    if relative_luminance(surface_rgb) < 0.22 {
        mix_rgb(surface_rgb, 0xFFFFFF, 0.07)
    } else {
        mix_rgb(surface_rgb, 0xFFFFFF, 0.35)
    }
}

/// Derives `(accent_hover, accent_pressed, accent_subtle, text_on_accent)` with WCAG AA text contrast.
pub fn derive_accent_variants(accent_rgb: u32, surface_rgb: u32) -> (u32, u32, u32, u32) {
    let is_dark_accent = relative_luminance(accent_rgb) < 0.28;
    let hover = if is_dark_accent {
        mix_rgb(accent_rgb, 0xFFFFFF, 0.14)
    } else {
        mix_rgb(accent_rgb, 0x000000, 0.12)
    };
    let pressed = mix_rgb(accent_rgb, 0x000000, 0.22);
    let subtle = mix_rgb(surface_rgb, accent_rgb, 0.20);
    let text_on_accent = if contrast_ratio(0xFFFFFF, accent_rgb) >= contrast_ratio(0x000000, accent_rgb) {
        0xFFFFFF
    } else if contrast_ratio(0x111113, accent_rgb) >= 4.5 {
        0x111113
    } else {
        0x000000
    };
    (hover, pressed, subtle, text_on_accent)
}

/// Returns `true` when any custom color would fail WCAG AA (`< 4.5:1`) with the default dark/light
/// text color, indicating that automatic WCAG AA contrast adjustment is actively protecting readability.
pub fn custom_colors_triggered_contrast_guard(
    canvas: Option<u32>,
    surface: Option<u32>,
    sidebar: Option<u32>,
    accent: Option<u32>,
    dark: bool,
) -> bool {
    let default_text = if dark { dark::K_TEXT_PRIMARY.rgb } else { K_TEXT_PRIMARY.rgb };
    let default_sec = if dark { dark::K_TEXT_SECONDARY.rgb } else { K_TEXT_SECONDARY.rgb };
    for bg in [canvas, surface, sidebar].into_iter().flatten() {
        if contrast_ratio(default_text, bg) < 4.5 || contrast_ratio(default_sec, bg) < 4.5 {
            return true;
        }
    }
    if let Some(acc) = accent {
        let default_on_acc = if dark { dark::K_TEXT_ON_ACCENT.rgb } else { K_TEXT_ON_ACCENT.rgb };
        if contrast_ratio(default_on_acc, acc) < 4.5 {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Installed CJK-Safe UI Font Fallback Resolver (Zero `口` Tofu Boxes across Windows Locales)
// ---------------------------------------------------------------------------------------------

/// Returns the BCP-47 locale tag for DirectWrite `CreateTextFormat` matching `lang`.
pub fn bcp47_locale_for_language(lang: crate::ui::i18n::Language) -> &'static str {
    use crate::ui::i18n::Language;
    match lang {
        Language::English => "en-US",
        Language::TraditionalChineseTw => "zh-TW",
        Language::TraditionalChineseHk => "zh-HK",
        Language::SimplifiedChinese => "zh-CN",
        Language::Japanese => "ja-JP",
        Language::German => "de-DE",
    }
}

/// Probes all font family names installed on this Windows machine once per process via `EnumFontFamiliesExW`.
fn installed_font_families_lower() -> &'static [String] {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<String>> = OnceLock::new();
    CACHE.get_or_init(|| {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::{
            EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
        };
        unsafe extern "system" fn enum_proc(
            lpelfe: *const LOGFONTW,
            _lpntme: *const TEXTMETRICW,
            _font_type: u32,
            lparam: windows::Win32::Foundation::LPARAM,
        ) -> i32 {
            if lpelfe.is_null() || lparam.0 == 0 {
                return 1;
            }
            let out = &mut *(lparam.0 as *mut Vec<String>);
            let face = &(*lpelfe).lfFaceName;
            let len = face.iter().position(|&c| c == 0).unwrap_or(face.len());
            if len > 0 {
                let name = String::from_utf16_lossy(&face[..len]);
                if !name.starts_with('@') {
                    out.push(name.to_ascii_lowercase());
                }
            }
            1
        }
        let mut names: Vec<String> = Vec::with_capacity(256);
        unsafe {
            let dc = GetDC(HWND::default());
            if !dc.is_invalid() {
                let mut lf = LOGFONTW::default();
                lf.lfCharSet = DEFAULT_CHARSET;
                EnumFontFamiliesExW(
                    dc,
                    &lf,
                    Some(enum_proc),
                    windows::Win32::Foundation::LPARAM(&mut names as *mut Vec<String> as isize),
                    0,
                );
                let _ = ReleaseDC(HWND::default(), dc);
            }
        }
        names.sort();
        names.dedup();
        names
    })
}

/// Checks whether a font family is actually installed on this Windows installation.
pub fn is_font_installed(family: &str) -> bool {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return false;
    }
    let needle = trimmed.to_ascii_lowercase();
    installed_font_families_lower()
        .binary_search(&needle)
        .is_ok()
}

/// Resolves the best *installed* CJK-capable system UI font for `lang`, guaranteeing zero `口` tofu
/// boxes on Windows 7 SP1 through Windows 11 regardless of OS UI language or stripped font packs.
pub fn resolve_installed_ui_font_for_language(lang: crate::ui::i18n::Language) -> &'static str {
    use crate::ui::i18n::Language;
    let candidates: &[&str] = match lang {
        Language::TraditionalChineseTw | Language::TraditionalChineseHk => &[
            "Microsoft JhengHei UI",
            "Microsoft JhengHei",
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "PMingLiU",
            "SimSun",
            "Yu Gothic UI",
            "Meiryo UI",
            "Segoe UI",
        ],
        Language::SimplifiedChinese => &[
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "Microsoft JhengHei UI",
            "Microsoft JhengHei",
            "SimSun",
            "Yu Gothic UI",
            "Segoe UI",
        ],
        Language::Japanese => &[
            "Yu Gothic UI",
            "Meiryo UI",
            "Meiryo",
            "MS UI Gothic",
            "Microsoft JhengHei UI",
            "Microsoft YaHei UI",
            "Segoe UI",
        ],
        Language::English | Language::German => &[
            "Segoe UI",
            "Microsoft JhengHei UI",
            "Microsoft YaHei UI",
            "Tahoma",
            "Arial",
        ],
    };
    for &cand in candidates {
        if is_font_installed(cand) {
            return cand;
        }
    }
    FONT_FAMILY_FALLBACK
}

/// Resolves the best installed UI font for the currently active `i18n::current_language()`.
pub fn resolve_installed_ui_font() -> &'static str {
    resolve_installed_ui_font_for_language(crate::ui::i18n::current_language())
}

/// Resolves a DirectWrite font family name: keeps `requested` if installed, otherwise falls back
/// to the best installed font for `lang` (preferring `Segoe UI Variable Text` on Win11 for Latin).
pub fn resolve_dwrite_font_family(requested: &str, lang: crate::ui::i18n::Language) -> String {
    let trimmed = requested.trim();
    if !trimmed.is_empty() && is_font_installed(trimmed) {
        return trimmed.to_owned();
    }
    use crate::ui::i18n::Language;
    if matches!(lang, Language::English | Language::German) && is_font_installed(FONT_FAMILY_VARIABLE) {
        return FONT_FAMILY_VARIABLE.to_owned();
    }
    resolve_installed_ui_font_for_language(lang).to_owned()
}

// ---------------------------------------------------------------------------------------------
// Typography (contract 2.2). Sizes and line heights are DIPs.
// ---------------------------------------------------------------------------------------------

/// Preferred variable font family.
pub const FONT_FAMILY_VARIABLE: &str = "Segoe UI Variable Text";
/// Fallback family for Windows versions without the variable font.
pub const FONT_FAMILY_FALLBACK: &str = "Segoe UI";

/// Type role: size, line height and weight (all sizes in DIPs).
#[derive(Debug, Clone, Copy)]
pub struct TextStyle {
    /// Font size in DIPs.
    pub size: f32,
    /// Line height in DIPs.
    pub line_height: f32,
    /// DirectWrite weight (400 or 600 only).
    pub weight: DWRITE_FONT_WEIGHT,
}

/// 48 DIP / 600, 56 DIP line (Hero title for Startup Loading).
pub const TEXT_HERO: TextStyle = TextStyle {
    size: 48.0,
    line_height: 56.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 36 DIP / 600, 42 DIP line (Large percentage for active card).
pub const TEXT_PERCENT: TextStyle = TextStyle {
    size: 36.0,
    line_height: 42.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 32 DIP / 600, 38 DIP line (Page title for Transfers).
pub const TEXT_PAGE_TITLE: TextStyle = TextStyle {
    size: 32.0,
    line_height: 38.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 18 DIP / 600, 24 DIP line (Section & Card title).
pub const TEXT_SUBTITLE: TextStyle = TextStyle {
    size: 18.0,
    line_height: 24.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 20 DIP / 600, 24 DIP line.
pub const TEXT_DISPLAY: TextStyle = TextStyle {
    size: 20.0,
    line_height: 24.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 16 DIP / 600, 20 DIP line.
pub const TEXT_TITLE: TextStyle = TextStyle {
    size: 16.0,
    line_height: 20.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 14 DIP / 400, 18 DIP line.
pub const TEXT_BODY: TextStyle = TextStyle {
    size: 14.0,
    line_height: 18.0,
    weight: DWRITE_FONT_WEIGHT_NORMAL,
};
/// 14 DIP / 600, 18 DIP line.
pub const TEXT_BODY_STRONG: TextStyle = TextStyle {
    size: 14.0,
    line_height: 18.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 12 DIP / 400, 16 DIP line.
pub const TEXT_CAPTION: TextStyle = TextStyle {
    size: 12.0,
    line_height: 16.0,
    weight: DWRITE_FONT_WEIGHT_NORMAL,
};
/// 12 DIP / 600, 16 DIP line.
pub const TEXT_CAPTION_STRONG: TextStyle = TextStyle {
    size: 12.0,
    line_height: 16.0,
    weight: DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
/// 11 DIP / 400, 14 DIP line.
pub const TEXT_MICRO: TextStyle = TextStyle {
    size: 11.0,
    line_height: 14.0,
    weight: DWRITE_FONT_WEIGHT_NORMAL,
};

// ---------------------------------------------------------------------------------------------
// Spacing (contract 2.3). No other spacing value is allowed; compose from these.
// ---------------------------------------------------------------------------------------------

/// 4 DIP.
pub const SPACE_1: f32 = 4.0;
/// 8 DIP.
pub const SPACE_2: f32 = 8.0;
/// 12 DIP.
pub const SPACE_3: f32 = 12.0;
/// 16 DIP.
pub const SPACE_4: f32 = 16.0;
/// 24 DIP.
pub const SPACE_5: f32 = 24.0;
/// This is 32 DIP.
pub const SPACE_6: f32 = 32.0;

// ---------------------------------------------------------------------------------------------
// Radius (contract 2.4)
// ---------------------------------------------------------------------------------------------

/// Small radius (4 DIP).
pub const RADIUS_SM: f32 = 4.0;
/// Medium radius (6 DIP).
pub const RADIUS_MD: f32 = 6.0;
/// Large radius (8 DIP).
pub const RADIUS_LG: f32 = 8.0;

// ---------------------------------------------------------------------------------------------
// Stroke (contract 2.5)
// ---------------------------------------------------------------------------------------------

/// Control border.
pub const STROKE_CONTROL: f32 = 1.0;
/// Divider.
pub const STROKE_DIVIDER: f32 = 1.0;
/// Focus ring outer.
pub const STROKE_FOCUS: f32 = 2.0;
/// Focus ring inner.
pub const STROKE_FOCUS_INNER: f32 = 1.0;
/// Selected row state bar.
pub const STROKE_SELECTED_BAR: f32 = 3.0;
/// Progress bar (filled).
pub const STROKE_PROGRESS: f32 = 0.0;
/// Vector glyph stroke (check path, stepper glyphs).
pub const STROKE_GLYPH: f32 = 2.0;

// ---------------------------------------------------------------------------------------------
// Elevation (contract 2.6). Hard offset shadows; D2D 1.0 has no blur.
// ---------------------------------------------------------------------------------------------

/// Elevation 1 shadow offset.
pub const ELEVATION_1_OFFSET_Y: f32 = 2.0;
/// Elevation 2 shadow offset.
pub const ELEVATION_2_OFFSET_Y: f32 = 4.0;

// ---------------------------------------------------------------------------------------------
// Motion (contract 2.7)
// ---------------------------------------------------------------------------------------------

/// Fast motion (90 ms).
pub const MOTION_FAST_MS: i32 = 90;
/// Normal motion (150 ms).
pub const MOTION_NORMAL_MS: i32 = 150;
/// Slow motion (200 ms).
pub const MOTION_SLOW_MS: i32 = 200;
/// No motion.
pub const MOTION_NONE_MS: i32 = 0;

/// Standard ease control point x1.
pub const EASE_STANDARD_X1: f32 = 0.2;
/// Standard ease control point y1.
pub const EASE_STANDARD_Y1: f32 = 0.0;
/// Standard ease control point x2.
pub const EASE_STANDARD_X2: f32 = 0.0;
/// Standard ease control point y2.
pub const EASE_STANDARD_Y2: f32 = 1.0;
/// Enter ease control point x1.
pub const EASE_ENTER_X1: f32 = 0.4;
/// Enter ease control point y1.
pub const EASE_ENTER_Y1: f32 = 0.0;
/// Enter ease control point x2.
pub const EASE_ENTER_X2: f32 = 1.0;
/// Enter ease control point y2.
pub const EASE_ENTER_Y2: f32 = 1.0;

/// Resolves a duration against the reduced-motion setting (0 ms when reduced).
pub fn motion_duration(reduced_motion: bool, duration_ms: i32) -> i32 {
    if reduced_motion {
        MOTION_NONE_MS
    } else {
        duration_ms
    }
}

/// Clamps to `0.0..=1.0`.
pub fn clamp01(value: f32) -> f32 {
    if value <= 0.0 {
        0.0
    } else if value >= 1.0 {
        1.0
    } else {
        value
    }
}

/// Linear interpolation with a clamped t.
pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * clamp01(t)
}

/// One cubic Bezier component.
pub fn bezier_component(t: f32, p1: f32, p2: f32) -> f32 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

/// Solves x(t) = x for the CSS cubic-bezier(x1, y1, x2, y2) curve and returns y(t).
pub fn cubic_bezier_ease(x: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mut low = 0.0f32;
    let mut high = 1.0f32;
    let mut t = x;
    for _ in 0..24 {
        if bezier_component(t, x1, x2) < x {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) * 0.5;
    }
    bezier_component(t, y1, y2)
}

/// Standard easing curve.
pub fn ease_standard(t: f32) -> f32 {
    cubic_bezier_ease(
        t,
        EASE_STANDARD_X1,
        EASE_STANDARD_Y1,
        EASE_STANDARD_X2,
        EASE_STANDARD_Y2,
    )
}

/// Enter easing curve.
pub fn ease_enter(t: f32) -> f32 {
    cubic_bezier_ease(
        t,
        EASE_ENTER_X1,
        EASE_ENTER_Y1,
        EASE_ENTER_X2,
        EASE_ENTER_Y2,
    )
}

// ---------------------------------------------------------------------------------------------
// Component metrics (contract 3.x / 4.2)
// ---------------------------------------------------------------------------------------------

/// Command row height.
pub const K_COMMAND_ROW_HEIGHT: f32 = 44.0;
/// Standard button height.
pub const K_BUTTON_HEIGHT: f32 = 32.0;
/// Primary action height.
pub const K_PRIMARY_ACTION_HEIGHT: f32 = 36.0;
/// File-list row height.
pub const K_ROW_HEIGHT: f32 = 32.0;
/// File-list header height.
pub const K_LIST_HEADER_HEIGHT: f32 = 36.0;
/// Status strip height.
pub const K_STATUS_STRIP_HEIGHT: f32 = 104.0;
/// Content inset.
pub const K_CONTENT_INSET: f32 = 12.0;
/// Card padding.
pub const K_CARD_PADDING: f32 = 8.0;
/// Field padding.
pub const K_FIELD_PADDING: f32 = 12.0;
/// Button padding.
pub const K_BUTTON_PADDING: f32 = 16.0;
/// Minimum hit target.
pub const K_MIN_HIT_TARGET: f32 = 32.0;
/// Checkbox box size.
pub const K_CHECKBOX_SIZE: f32 = 20.0;
/// Gap between checkbox and label.
pub const K_CHECKBOX_LABEL_GAP: f32 = 8.0;
/// Segmented control height.
pub const K_SEGMENTED_HEIGHT: f32 = 32.0;
/// Gap between segments.
pub const K_SEGMENT_GAP: f32 = 4.0;
/// Stepper button width.
pub const K_STEPPER_BUTTON_WIDTH: f32 = 32.0;
/// Stepper value width.
pub const K_STEPPER_VALUE_WIDTH: f32 = 64.0;
/// Stepper total width.
pub const K_STEPPER_WIDTH: f32 = 128.0;
/// Stepper maximum value.
pub const K_STEPPER_MAX: f32 = 32.0;
/// Progress track height.
pub const K_PROGRESS_TRACK_HEIGHT: f32 = 8.0;
/// Per-row progress cell height.
pub const K_PROGRESS_CELL_HEIGHT: f32 = 6.0;
/// Progress percent column width.
pub const K_PROGRESS_PERCENT_WIDTH: f32 = 28.0;
/// Progress track reserve inside its cell.
pub const K_PROGRESS_CELL_RESERVE: f32 = 36.0;
/// Scrollbar width.
pub const K_SCROLLBAR_WIDTH: f32 = 4.0;
/// Scrollbar inset.
pub const K_SCROLLBAR_INSET: f32 = 6.0;
/// Vector glyph size.
pub const K_GLYPH_SIZE: f32 = 12.0;
/// List compact breakpoint.
pub const K_LIST_COMPACT_BREAKPOINT: f32 = 640.0;
/// Size column width (wide layout).
pub const K_COLUMN_WIDTH_SIZE_WIDE: f32 = 88.0;
/// Size column width (compact layout).
pub const K_COLUMN_WIDTH_SIZE_COMPACT: f32 = 72.0;
/// State column width (wide layout).
pub const K_COLUMN_WIDTH_STATE_WIDE: f32 = 96.0;
/// State column width (compact layout).
pub const K_COLUMN_WIDTH_STATE_COMPACT: f32 = 80.0;
/// Progress column width (wide layout).
pub const K_COLUMN_WIDTH_PROGRESS_WIDE: f32 = 120.0;
/// Progress column width (compact layout).
pub const K_COLUMN_WIDTH_PROGRESS_COMPACT: f32 = 96.0;
/// Column gap (wide layout).
pub const K_COLUMN_GAP_WIDE: f32 = 12.0;
/// Column gap (compact layout).
pub const K_COLUMN_GAP_COMPACT: f32 = 8.0;
/// Two-line source field minimum height.
pub const K_SOURCE_FIELD_TWO_LINE_MIN_HEIGHT: f32 = 50.0;
/// Gap between the two source lines.
pub const K_SOURCE_LINE_GAP: f32 = 2.0;
/// List header text top offset.
pub const K_LIST_HEADER_TEXT_TOP: f32 = 10.0;
/// Options rail "If exists" caption top offset.
pub const K_RAIL_POLICY_CAPTION_TOP: f32 = 68.0;
/// Segmented control inset.
pub const K_SEGMENT_INSET: f32 = 2.0;
/// Legacy advanced label column width (pre-layout-rewrite compatibility only).
pub const K_LEGACY_LABEL_COLUMN_WIDTH: f32 = 82.0;
/// Legacy advanced label gap.
pub const K_LEGACY_LABEL_GAP: f32 = 6.0;
/// Legacy advanced state height.
pub const K_LEGACY_STATE_HEIGHT: f32 = 24.0;
/// Legacy advanced detail gap.
pub const K_LEGACY_DETAIL_GAP: f32 = 2.0;
/// Empty-state maximum width.
pub const K_EMPTY_STATE_MAX_WIDTH: f32 = 360.0;
/// Empty-state title height.
pub const K_EMPTY_STATE_TITLE_HEIGHT: f32 = 28.0;
/// Empty-state body height.
pub const K_EMPTY_STATE_BODY_HEIGHT: f32 = 44.0;
/// Empty-state body minimum height.
pub const K_EMPTY_STATE_MIN_HEIGHT_FOR_BODY: f32 = 160.0;
/// Empty-state title minimum height.
pub const K_EMPTY_STATE_MIN_HEIGHT_FOR_TITLE: f32 = 96.0;
/// Command-row summary minimum width.
pub const K_COMMAND_ROW_SUMMARY_MIN_WIDTH: f32 = 736.0;

// ---------------------------------------------------------------------------------------------
// Geometry helpers (all DIPs; convert to pixels only for native HWND rectangles)
// ---------------------------------------------------------------------------------------------

/// An all-zero DIP rectangle (the Rust equivalent of a default-initialized `D2D1_RECT_F`).
pub const EMPTY_RECT: D2D_RECT_F = D2D_RECT_F {
    left: 0.0,
    top: 0.0,
    right: 0.0,
    bottom: 0.0,
};

/// Builds a DIP rectangle.
pub const fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// Rectangle width in DIPs.
pub fn width(rect: D2D_RECT_F) -> f32 {
    rect.right - rect.left
}

/// Rectangle height in DIPs.
pub fn height(rect: D2D_RECT_F) -> f32 {
    rect.bottom - rect.top
}

/// True for an empty/zero-size rectangle.
pub fn is_empty(rect: D2D_RECT_F) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

/// Shrinks a rectangle by `amount` DIPs on every side.
pub fn inset(rect: D2D_RECT_F, amount: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left + amount,
        top: rect.top + amount,
        right: rect.right - amount,
        bottom: rect.bottom - amount,
    }
}

/// True when the DIP point lies inside the rectangle (inclusive edges).
pub fn contains(rect: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
}

/// `Px(dip) = lround(dip * dpi / 96)` for HWND/native rectangles (contract 4.4).
pub fn px(dip: f32, dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    (dip * effective_dpi as f32 / 96.0).round() as i32
}

/// Converts DIPs to a float pixel value for the given DPI.
pub fn dip_to_px(dip: f32, dpi: u32) -> f32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    dip * effective_dpi as f32 / 96.0
}

/// Helper to draw a Fluent styled button via Win32 GDI in owner-drawn dialog buttons.
pub fn draw_fluent_button(
    dc: windows::Win32::Graphics::Gdi::HDC,
    rc: &windows::Win32::Foundation::RECT,
    text: &str,
    is_accent: bool,
    is_pressed: bool,
    is_disabled: bool,
    is_dark: bool,
    font: windows::Win32::Graphics::Gdi::HFONT,
) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, RoundRect, SelectObject, SetBkMode,
        SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HGDIOBJ, PS_SOLID, TRANSPARENT,
    };

    let (bg_color, border_color, text_color) = if is_disabled {
        if is_dark {
            (COLORREF(0x00242424), COLORREF(0x00333333), COLORREF(0x00666666))
        } else {
            (COLORREF(0x00F0F0F0), COLORREF(0x00E0E0E0), COLORREF(0x00A0A0A0))
        }
    } else if is_accent {
        if is_pressed {
            (COLORREF(0x0096550C), COLORREF(0x007A4409), COLORREF(0x00FFFFFF))
        } else {
            (COLORREF(0x00BD6C0F), COLORREF(0x00BD6C0F), COLORREF(0x00FFFFFF))
        }
    } else {
        if is_dark {
            if is_pressed {
                (COLORREF(0x00383838), COLORREF(0x004F4F4F), COLORREF(0x00FFFFFF))
            } else {
                (COLORREF(0x002D2D2D), COLORREF(0x003F3F3F), COLORREF(0x00FFFFFF))
            }
        } else {
            if is_pressed {
                (COLORREF(0x00E5E5E5), COLORREF(0x00B0B0B0), COLORREF(0x001B1B1B))
            } else {
                (COLORREF(0x00FFFFFF), COLORREF(0x00D1D1D1), COLORREF(0x001B1B1B))
            }
        }
    };

    let w = (rc.right - rc.left).max(1) as f32;
    let h = (rc.bottom - rc.top).max(1) as f32;
    if crate::ui::dark_controls::with_d2d_dc(dc, rc, |rt, wf| unsafe {
        let box_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: (w - 0.5).max(1.0),
            bottom: (h - 0.5).max(1.0),
        };
        let c_bg = crate::ui::dark_controls::d2d_color_from_colorref(bg_color);
        rt.Clear(Some(&c_bg));
        crate::ui::dark_controls::d2d_fill_rounded_rect(
            rt,
            box_rc,
            4.5,
            bg_color,
            Some((border_color, 1.0)),
        );
        let text_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: 6.0,
            top: 0.0,
            right: (w - 6.0).max(6.0),
            bottom: h,
        };
        crate::ui::dark_controls::d2d_draw_text_with_font(
            rt,
            wf,
            text,
            text_rc,
            font,
            (h * 0.46).max(13.0),
            is_accent,
            true,
            text_color,
        );
    }) {
        return;
    }

    let brush = unsafe { CreateSolidBrush(bg_color) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, border_color) };
    unsafe {
        let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, rc.left, rc.top, rc.right, rc.bottom, 6, 6);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, text_color);
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut wide_text = crate::core::path_utils::to_wide(text);
        let mut r = *rc;
        DrawTextW(dc, &mut wide_text, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, old_font);
    }
}

/// Draws an owner-drawn Fluent danger button (crimson fill, white text) for destructive actions.
#[allow(clippy::too_many_arguments)]
pub fn draw_fluent_danger_button(
    dc: windows::Win32::Graphics::Gdi::HDC,
    rc: &windows::Win32::Foundation::RECT,
    text: &str,
    is_pressed: bool,
    is_disabled: bool,
    is_dark: bool,
    font: windows::Win32::Graphics::Gdi::HFONT,
) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, RoundRect, SelectObject, SetBkMode,
        SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HGDIOBJ, PS_SOLID, TRANSPARENT,
    };

    let (bg_color, border_color, text_color) = if is_disabled {
        if is_dark {
            (COLORREF(0x00242424), COLORREF(0x00333333), COLORREF(0x00666666))
        } else {
            (COLORREF(0x00F0F0F0), COLORREF(0x00E0E0E0), COLORREF(0x00A0A0A0))
        }
    } else if is_pressed {
        // #A42317 (BGR: 0x001723A4)
        (COLORREF(0x001723A4), COLORREF(0x00121B84), COLORREF(0x00FFFFFF))
    } else {
        // Fluent danger red #C42B1C (BGR: 0x001C2BC4)
        (COLORREF(0x001C2BC4), COLORREF(0x001C2BC4), COLORREF(0x00FFFFFF))
    };

    let w = (rc.right - rc.left).max(1) as f32;
    let h = (rc.bottom - rc.top).max(1) as f32;
    if crate::ui::dark_controls::with_d2d_dc(dc, rc, |rt, wf| unsafe {
        let box_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: (w - 0.5).max(1.0),
            bottom: (h - 0.5).max(1.0),
        };
        let c_bg = crate::ui::dark_controls::d2d_color_from_colorref(bg_color);
        rt.Clear(Some(&c_bg));
        crate::ui::dark_controls::d2d_fill_rounded_rect(
            rt,
            box_rc,
            4.5,
            bg_color,
            Some((border_color, 1.0)),
        );
        let text_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: 6.0,
            top: 0.0,
            right: (w - 6.0).max(6.0),
            bottom: h,
        };
        crate::ui::dark_controls::d2d_draw_text_with_font(
            rt,
            wf,
            text,
            text_rc,
            font,
            (h * 0.46).max(13.0),
            true,
            true,
            text_color,
        );
    }) {
        return;
    }

    let brush = unsafe { CreateSolidBrush(bg_color) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, border_color) };
    unsafe {
        let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, rc.left, rc.top, rc.right, rc.bottom, 6, 6);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, text_color);
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut wide_text = crate::core::path_utils::to_wide(text);
        let mut r = *rc;
        DrawTextW(dc, &mut wide_text, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, old_font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        GetSysColor, COLOR_3DSHADOW, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
        COLOR_WINDOW, COLOR_WINDOWFRAME, COLOR_WINDOWTEXT,
    };

    fn color(token: ColorToken) -> Color {
        make_light_palette().colors[token_index(token)]
    }

    fn hex(value: Color) -> u32 {
        value.rgb & 0x00FF_FFFF
    }

    #[test]
    fn light_palette_matches_contract_2_1() {
        // (token, packed 0xRRGGBB, alpha) ??verbatim from docs/ui-redesign/02-design-system.md 2.1
        // and src/ui/Theme.h.
        let expected: [(ColorToken, u32, f32); 32] = [
            (ColorToken::Canvas, 0xF3_F3F3, 1.0),
            (ColorToken::Surface, 0xFF_FFFF, 1.0),
            (ColorToken::SurfaceRaised, 0xFF_FFFF, 1.0),
            (ColorToken::SurfaceSunken, 0xED_EDED, 1.0),
            (ColorToken::SurfaceHover, 0xF7_F7F7, 1.0),
            (ColorToken::BorderSubtle, 0xE1_E1E1, 1.0),
            (ColorToken::BorderControl, 0x80_8080, 1.0),
            (ColorToken::TextPrimary, 0x1B_1B1B, 1.0),
            (ColorToken::TextSecondary, 0x5C_5C5C, 1.0),
            (ColorToken::TextTertiary, 0x66_6666, 1.0),
            (ColorToken::TextDisabled, 0xA6_A6A6, 1.0),
            (ColorToken::TextOnAccent, 0xFF_FFFF, 1.0),
            (ColorToken::Accent, 0x0F_6CBD, 1.0),
            (ColorToken::AccentHover, 0x11_5EA3, 1.0),
            (ColorToken::AccentPressed, 0x0C_3B5E, 1.0),
            (ColorToken::AccentSubtle, 0xE5_F1FB, 1.0),
            (ColorToken::Success, 0x10_7C10, 1.0),
            (ColorToken::Warning, 0x9D_5D00, 1.0),
            (ColorToken::Danger, 0xC4_2B1C, 1.0),
            (ColorToken::DangerHover, 0xA4_262C, 1.0),
            (ColorToken::DangerPressed, 0x8E_1F1F, 1.0),
            (ColorToken::Selection, 0xCC_E4F7, 1.0),
            (ColorToken::SelectionText, 0x1B_1B1B, 1.0),
            (ColorToken::ProgressTrack, 0xE1_E1E1, 1.0),
            (ColorToken::ProgressFill, 0x0F_6CBD, 1.0),
            (ColorToken::ProgressPaused, 0x9D_5D00, 1.0),
            (ColorToken::FocusOuter, 0x00_0000, 1.0),
            (ColorToken::FocusInner, 0xFF_FFFF, 1.0),
            (ColorToken::Shadow, 0x00_0000, 0.10),
            (ColorToken::ShadowStrong, 0x00_0000, 0.12),
            (ColorToken::Scrim, 0x00_0000, 0.40),
            (ColorToken::Transparent, 0x00_0000, 0.0),
        ];
        let palette = make_light_palette();
        for (token, rgb_value, alpha) in expected {
            let value = palette.colors[token_index(token)];
            assert_eq!(hex(value), rgb_value, "{token:?} packed rgb");
            assert_eq!(value.alpha, alpha, "{token:?} alpha");
        }
        assert_eq!(COLOR_TOKEN_COUNT, 44);
        assert_eq!(ColorToken::Count as usize, COLOR_TOKEN_COUNT);
        assert_eq!(hex(palette.colors[token_index(ColorToken::SidebarBackground)]), K_FLUENT_SIDEBAR_BG.rgb);
        assert_eq!(hex(palette.colors[token_index(ColorToken::SidebarTextPrimary)]), K_TEXT_PRIMARY.rgb);
        assert_eq!(hex(palette.colors[token_index(ColorToken::FolderFill)]), 0xC9_9224);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeVideo)]), 0x88_1798);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeArchive)]), 0xB8_5C00);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeDisk)]), 0x00_78D4);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeDoc)]), 0x10_7C10);
    }

    #[test]
    fn dark_palette_is_the_reserved_contract_slot_set() {
        let expected: [(ColorToken, u32, f32); 32] = [
            (ColorToken::Canvas, 0x1F_1F1F, 1.0),
            (ColorToken::Surface, 0x2B_2B2B, 1.0),
            (ColorToken::SurfaceRaised, 0x32_3232, 1.0),
            (ColorToken::SurfaceSunken, 0x18_1818, 1.0),
            (ColorToken::SurfaceHover, 0x38_3838, 1.0),
            (ColorToken::BorderSubtle, 0x3D_3D3D, 1.0),
            (ColorToken::BorderControl, 0x8C_8C8C, 1.0),
            (ColorToken::TextPrimary, 0xFF_FFFF, 1.0),
            (ColorToken::TextSecondary, 0xC7_C7C7, 1.0),
            (ColorToken::TextTertiary, 0xA0_A0A0, 1.0),
            (ColorToken::TextDisabled, 0x8E_8E8E, 1.0),
            (ColorToken::TextOnAccent, 0x00_0000, 1.0),
            (ColorToken::Accent, 0x4C_C2FF, 1.0),
            (ColorToken::AccentHover, 0x6F_D0FF, 1.0),
            (ColorToken::AccentPressed, 0x2A_9FD8, 1.0),
            (ColorToken::AccentSubtle, 0x1B_3A4B, 1.0),
            (ColorToken::Success, 0x6C_CB5F, 1.0),
            (ColorToken::Warning, 0xFC_E100, 1.0),
            (ColorToken::Danger, 0xFF_99A4, 1.0),
            (ColorToken::DangerHover, 0xFF_B3BC, 1.0),
            (ColorToken::DangerPressed, 0xE0_6C78, 1.0),
            (ColorToken::Selection, 0x26_4F78, 1.0),
            (ColorToken::SelectionText, 0xFF_FFFF, 1.0),
            (ColorToken::ProgressTrack, 0x3D_3D3D, 1.0),
            (ColorToken::ProgressFill, 0x4C_C2FF, 1.0),
            (ColorToken::ProgressPaused, 0xFC_E100, 1.0),
            (ColorToken::FocusOuter, 0xFF_FFFF, 1.0),
            (ColorToken::FocusInner, 0x00_0000, 1.0),
            (ColorToken::Shadow, 0x00_0000, 0.35),
            (ColorToken::ShadowStrong, 0x00_0000, 0.45),
            (ColorToken::Scrim, 0x00_0000, 0.60),
            (ColorToken::Transparent, 0x00_0000, 0.0),
        ];
        let palette = make_dark_palette();
        for (token, rgb_value, alpha) in expected {
            let value = palette.colors[token_index(token)];
            assert_eq!(hex(value), rgb_value, "{token:?} packed rgb");
            assert_eq!(value.alpha, alpha, "{token:?} alpha");
        }
        assert_eq!(hex(palette.colors[token_index(ColorToken::FolderFill)]), 0xD6_A64E);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeVideo)]), 0xC5_86C0);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeArchive)]), 0xE2_9A52);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeDisk)]), 0x56_B6F6);
        assert_eq!(hex(palette.colors[token_index(ColorToken::BadgeDoc)]), 0x6C_CB5F);
    }

    #[test]
    fn system_color_swaps_colorref_byte_order() {
        // A COLORREF of 0x00BBGGRR must become packed 0xRRGGBB. GetSysColor is not mockable, so
        // the conversion is asserted through its documented inverse on real system values.
        for index in [
            COLOR_WINDOW,
            COLOR_WINDOWTEXT,
            COLOR_WINDOWFRAME,
            COLOR_HIGHLIGHT,
            COLOR_HIGHLIGHTTEXT,
            COLOR_GRAYTEXT,
            COLOR_3DSHADOW,
        ] {
            // SAFETY: GetSysColor has no preconditions.
            let raw: u32 = unsafe { GetSysColor(index) } & 0x00FF_FFFF;
            let expected = (((raw & 0xFF) << 16) | (raw & 0x00FF00) | ((raw >> 16) & 0xFF)) as u32;
            assert_eq!(hex(system_color(index)), expected);
        }
    }

    #[test]
    fn high_contrast_palette_maps_system_colors_per_contract_5_4() {
        let palette = high_contrast_palette();
        let window = system_color(COLOR_WINDOW);
        let window_text = system_color(COLOR_WINDOWTEXT);
        let frame = system_color(COLOR_WINDOWFRAME);
        let highlight = system_color(COLOR_HIGHLIGHT);
        let highlight_text = system_color(COLOR_HIGHLIGHTTEXT);
        let gray_text = system_color(COLOR_GRAYTEXT);
        let shadow_3d = system_color(COLOR_3DSHADOW);

        for token in [
            ColorToken::Canvas,
            ColorToken::Surface,
            ColorToken::SurfaceRaised,
            ColorToken::SurfaceSunken,
            ColorToken::SurfaceHover,
            ColorToken::AccentSubtle,
            ColorToken::FocusInner,
        ] {
            assert_eq!(palette.colors[token_index(token)], window, "{token:?}");
        }
        for token in [ColorToken::BorderSubtle, ColorToken::BorderControl] {
            assert_eq!(palette.colors[token_index(token)], frame, "{token:?}");
        }
        for token in [
            ColorToken::TextPrimary,
            ColorToken::TextSecondary,
            ColorToken::TextTertiary,
            ColorToken::Success,
            ColorToken::Warning,
            ColorToken::Danger,
        ] {
            assert_eq!(palette.colors[token_index(token)], window_text, "{token:?}");
        }
        for token in [
            ColorToken::Accent,
            ColorToken::AccentHover,
            ColorToken::AccentPressed,
            ColorToken::DangerHover,
            ColorToken::DangerPressed,
            ColorToken::Selection,
            ColorToken::ProgressFill,
            ColorToken::ProgressPaused,
            ColorToken::FocusOuter,
        ] {
            assert_eq!(palette.colors[token_index(token)], highlight, "{token:?}");
        }
        for token in [ColorToken::TextOnAccent, ColorToken::SelectionText] {
            assert_eq!(
                palette.colors[token_index(token)],
                highlight_text,
                "{token:?}"
            );
        }
        assert_eq!(
            palette.colors[token_index(ColorToken::TextDisabled)],
            gray_text
        );
        assert_eq!(
            palette.colors[token_index(ColorToken::ProgressTrack)],
            shadow_3d
        );
        for token in [
            ColorToken::Shadow,
            ColorToken::ShadowStrong,
            ColorToken::Scrim,
            ColorToken::Transparent,
        ] {
            assert_eq!(
                palette.colors[token_index(token)],
                K_TRANSPARENT,
                "{token:?}"
            );
        }
    }

    #[test]
    fn to_d2d1_uses_srgb_channels_and_straight_alpha() {
        let accent = to_d2d1(color(ColorToken::Accent));
        assert!((accent.r - 0x0F as f32 / 255.0).abs() < f32::EPSILON);
        assert!((accent.g - 0x6C as f32 / 255.0).abs() < f32::EPSILON);
        assert!((accent.b - 0xBD as f32 / 255.0).abs() < f32::EPSILON);
        assert_eq!(accent.a, 1.0);

        let shadow = to_d2d1(color(ColorToken::Shadow));
        assert_eq!(shadow.r, 0.0);
        assert_eq!(shadow.a, 0.10);
    }

    #[test]
    fn typography_tokens_match_contract_2_2() {
        let expected: [(TextStyle, f32, f32, i32); 7] = [
            (TEXT_DISPLAY, 20.0, 24.0, 600),
            (TEXT_TITLE, 16.0, 20.0, 600),
            (TEXT_BODY, 14.0, 18.0, 400),
            (TEXT_BODY_STRONG, 14.0, 18.0, 600),
            (TEXT_CAPTION, 12.0, 16.0, 400),
            (TEXT_CAPTION_STRONG, 12.0, 16.0, 600),
            (TEXT_MICRO, 11.0, 14.0, 400),
        ];
        for (style, size, line_height, weight) in expected {
            assert_eq!(style.size, size);
            assert_eq!(style.line_height, line_height);
            assert_eq!(style.weight.0, weight);
        }
        assert_eq!(FONT_FAMILY_VARIABLE, "Segoe UI Variable Text");
        assert_eq!(FONT_FAMILY_FALLBACK, "Segoe UI");
    }

    #[test]
    fn spacing_radius_stroke_and_elevation_tokens_match_contract() {
        assert_eq!(
            [SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_5, SPACE_6],
            [4.0, 8.0, 12.0, 16.0, 24.0, 32.0]
        );
        assert_eq!([RADIUS_SM, RADIUS_MD, RADIUS_LG], [4.0, 6.0, 8.0]);
        assert_eq!(STROKE_CONTROL, 1.0);
        assert_eq!(STROKE_DIVIDER, 1.0);
        assert_eq!(STROKE_FOCUS, 2.0);
        assert_eq!(STROKE_FOCUS_INNER, 1.0);
        assert_eq!(STROKE_SELECTED_BAR, 3.0);
        assert_eq!(STROKE_PROGRESS, 0.0);
        assert_eq!(STROKE_GLYPH, 2.0);
        assert_eq!(ELEVATION_1_OFFSET_Y, 2.0);
        assert_eq!(ELEVATION_2_OFFSET_Y, 4.0);
    }

    #[test]
    fn motion_tokens_and_easing_match_contract_2_7() {
        assert_eq!(
            [
                MOTION_FAST_MS,
                MOTION_NORMAL_MS,
                MOTION_SLOW_MS,
                MOTION_NONE_MS
            ],
            [90, 150, 200, 0]
        );
        assert_eq!(
            [
                EASE_STANDARD_X1,
                EASE_STANDARD_Y1,
                EASE_STANDARD_X2,
                EASE_STANDARD_Y2
            ],
            [0.2, 0.0, 0.0, 1.0]
        );
        assert_eq!(
            [EASE_ENTER_X1, EASE_ENTER_Y1, EASE_ENTER_X2, EASE_ENTER_Y2],
            [0.4, 0.0, 1.0, 1.0]
        );
        assert_eq!(motion_duration(false, MOTION_NORMAL_MS), 150);
        assert_eq!(motion_duration(true, MOTION_NORMAL_MS), 0);
        assert_eq!(ease_standard(0.0), 0.0);
        assert_eq!(ease_standard(1.0), 1.0);
        assert_eq!(ease_enter(0.0), 0.0);
        assert_eq!(ease_enter(1.0), 1.0);
        // The standard curve is decelerating: the halfway input is already past halfway.
        let half = ease_standard(0.5);
        assert!(half > 0.5, "ease_standard(0.5) = {half}");
        // Monotonic over the whole domain.
        let mut previous = 0.0;
        for step in 0..=20 {
            let value = ease_standard(step as f32 / 20.0);
            assert!(value >= previous, "not monotonic at {step}");
            previous = value;
        }
        assert_eq!(clamp01(-1.0), 0.0);
        assert_eq!(clamp01(2.0), 1.0);
        assert_eq!(lerp(10.0, 20.0, 0.5), 15.0);
        assert_eq!(bezier_component(0.0, 0.2, 0.0), 0.0);
        assert_eq!(bezier_component(1.0, 0.2, 0.0), 1.0);
    }

    #[test]
    fn component_metrics_match_contract_3_and_4_2() {
        assert_eq!(K_COMMAND_ROW_HEIGHT, 44.0);
        assert_eq!(K_BUTTON_HEIGHT, 32.0);
        assert_eq!(K_PRIMARY_ACTION_HEIGHT, 36.0);
        assert_eq!(K_ROW_HEIGHT, 32.0);
        assert_eq!(K_LIST_HEADER_HEIGHT, 36.0);
        assert_eq!(K_STATUS_STRIP_HEIGHT, 104.0);
        assert_eq!(K_CONTENT_INSET, 12.0);
        assert_eq!(K_CARD_PADDING, 8.0);
        assert_eq!(K_FIELD_PADDING, 12.0);
        assert_eq!(K_BUTTON_PADDING, 16.0);
        assert_eq!(K_MIN_HIT_TARGET, 32.0);
        assert_eq!(K_CHECKBOX_SIZE, 20.0);
        assert_eq!(K_CHECKBOX_LABEL_GAP, 8.0);
        assert_eq!(K_SEGMENTED_HEIGHT, 32.0);
        assert_eq!(K_SEGMENT_GAP, 4.0);
        assert_eq!(
            [
                K_STEPPER_BUTTON_WIDTH,
                K_STEPPER_VALUE_WIDTH,
                K_STEPPER_WIDTH,
                K_STEPPER_MAX
            ],
            [32.0, 64.0, 128.0, 32.0]
        );
        assert_eq!(K_PROGRESS_TRACK_HEIGHT, 8.0);
        assert_eq!(K_PROGRESS_CELL_HEIGHT, 6.0);
        assert_eq!(K_PROGRESS_PERCENT_WIDTH, 28.0);
        assert_eq!(K_PROGRESS_CELL_RESERVE, 36.0);
        assert_eq!(K_SCROLLBAR_WIDTH, 4.0);
        assert_eq!(K_SCROLLBAR_INSET, 6.0);
        assert_eq!(K_GLYPH_SIZE, 12.0);
        assert_eq!(K_LIST_COMPACT_BREAKPOINT, 640.0);
        assert_eq!(
            [
                K_COLUMN_WIDTH_SIZE_WIDE,
                K_COLUMN_WIDTH_STATE_WIDE,
                K_COLUMN_WIDTH_PROGRESS_WIDE,
                K_COLUMN_GAP_WIDE,
            ],
            [88.0, 96.0, 120.0, 12.0]
        );
        assert_eq!(
            [
                K_COLUMN_WIDTH_SIZE_COMPACT,
                K_COLUMN_WIDTH_STATE_COMPACT,
                K_COLUMN_WIDTH_PROGRESS_COMPACT,
                K_COLUMN_GAP_COMPACT,
            ],
            [72.0, 80.0, 96.0, 8.0]
        );
        assert_eq!(K_SOURCE_FIELD_TWO_LINE_MIN_HEIGHT, 50.0);
        assert_eq!(K_SOURCE_LINE_GAP, 2.0);
        assert_eq!(K_LIST_HEADER_TEXT_TOP, 10.0);
        assert_eq!(K_RAIL_POLICY_CAPTION_TOP, 68.0);
        assert_eq!(K_SEGMENT_INSET, 2.0);
        assert_eq!(
            [
                K_EMPTY_STATE_MAX_WIDTH,
                K_EMPTY_STATE_TITLE_HEIGHT,
                K_EMPTY_STATE_BODY_HEIGHT,
                K_EMPTY_STATE_MIN_HEIGHT_FOR_BODY,
                K_EMPTY_STATE_MIN_HEIGHT_FOR_TITLE,
            ],
            [360.0, 28.0, 44.0, 160.0, 96.0]
        );
        assert_eq!(K_COMMAND_ROW_SUMMARY_MIN_WIDTH, 736.0);
    }

    #[test]
    fn geometry_helpers_and_dpi_conversion_match_contract_4_4() {
        let sample = rect(10.0, 20.0, 110.0, 60.0);
        assert_eq!(width(sample), 100.0);
        assert_eq!(height(sample), 40.0);
        assert!(!is_empty(sample));
        assert!(is_empty(rect(0.0, 0.0, 0.0, 0.0)));
        assert!(is_empty(rect(10.0, 0.0, 10.0, 20.0)));
        let shrunk = inset(sample, 4.0);
        assert_eq!(
            (shrunk.left, shrunk.top, shrunk.right, shrunk.bottom),
            (14.0, 24.0, 106.0, 56.0)
        );
        assert!(contains(sample, 10.0, 20.0));
        assert!(contains(sample, 110.0, 60.0));
        assert!(!contains(sample, 9.0, 20.0));

        assert_eq!(px(24.0, 96), 24);
        assert_eq!(px(24.0, 120), 30);
        assert_eq!(px(24.0, 144), 36);
        assert_eq!(px(24.0, 192), 48);
        assert_eq!(px(14.0, 0), 14);
        assert_eq!(px(11.0, 120), 14); // 13.75 rounds to 14
        assert_eq!(dip_to_px(24.0, 120), 30.0);
        assert_eq!(dip_to_px(24.0, 0), 24.0);
    }

    #[test]
    fn wcag_contrast_engine_guarantees_aa_across_extreme_custom_colors() {
        for bg in [0x8B5CF6, 0x6C7088, 0x004040, 0xFFFFFF, 0x000000, 0xFCE100, 0x0EA5E9] {
            let (pri, sec) = best_text_pair_on(bg);
            assert!(
                contrast_ratio(pri, bg) >= 4.5,
                "primary text on #{bg:06X} failed WCAG AA: {}",
                contrast_ratio(pri, bg)
            );
            assert!(
                contrast_ratio(sec, bg) >= 4.5,
                "secondary text on #{bg:06X} failed WCAG AA: {}",
                contrast_ratio(sec, bg)
            );
            let (border, _) = best_border_on(bg);
            assert!(
                contrast_ratio(border, bg) >= 3.0,
                "control border on #{bg:06X} failed WCAG 3:1: {}",
                contrast_ratio(border, bg)
            );
            let (_, _, _, on_acc) = derive_accent_variants(bg, 0x1F1F1F);
            assert!(
                contrast_ratio(on_acc, bg) >= 4.5,
                "text on accent #{bg:06X} failed WCAG AA: {}",
                contrast_ratio(on_acc, bg)
            );
        }
        assert!(custom_colors_triggered_contrast_guard(
            Some(0x004040),
            Some(0x6C7088),
            Some(0x8B5CF6),
            Some(0x0078D4),
            true
        ));
    }

    #[test]
    fn preset_theme_colors_and_locale_mapping_cover_all_presets() {
        let ocean = preset_theme_colors("ocean", true);
        assert_eq!(rgb_to_hex(ocean.canvas), "#0F172A");
        assert_eq!(rgb_to_hex(ocean.surface), "#1E293B");
        assert_eq!(rgb_to_hex(ocean.sidebar), "#0B1120");
        assert_eq!(rgb_to_hex(ocean.accent), "#38BDF8");
        assert_eq!(
            bcp47_locale_for_language(crate::ui::i18n::Language::TraditionalChineseTw),
            "zh-TW"
        );
        assert!(!resolve_installed_ui_font_for_language(
            crate::ui::i18n::Language::TraditionalChineseTw
        )
        .is_empty());
    }

    #[test]
    fn seasonal_themes_are_year_round_and_in_season_badges_match_calendar() {
        assert_eq!(seasonal_themes_for_month(1), vec![SeasonalTheme::ChineseNewYear]);
        assert_eq!(seasonal_themes_for_month(2), vec![SeasonalTheme::ChineseNewYear]);
        assert_eq!(
            seasonal_themes_for_month(3),
            vec![SeasonalTheme::Easter, SeasonalTheme::Sakura]
        );
        assert_eq!(
            seasonal_themes_for_month(4),
            vec![SeasonalTheme::Easter, SeasonalTheme::Sakura]
        );
        assert_eq!(seasonal_themes_for_month(5), vec![SeasonalTheme::Sakura]);
        for m in 6..=8 {
            assert!(seasonal_themes_for_month(m).is_empty(), "month {m} has no holiday badge");
        }
        assert_eq!(seasonal_themes_for_month(9), vec![SeasonalTheme::MidAutumn]);
        assert_eq!(
            seasonal_themes_for_month(10),
            vec![SeasonalTheme::MidAutumn, SeasonalTheme::Halloween]
        );
        assert!(seasonal_themes_for_month(11).is_empty());
        assert_eq!(seasonal_themes_for_month(12), vec![SeasonalTheme::Christmas]);

        // Year-round explicit selection works in any month
        for id in ["christmas", "cny", "easter", "sakura", "mid_autumn", "halloween"] {
            assert_eq!(effective_color_theme_preset(id, 6), id);
            assert!(active_seasonal_theme_for_month(id, 6).is_some());
            let dark = preset_theme_colors(id, true);
            let light = preset_theme_colors(id, false);
            assert_ne!(dark.canvas, light.canvas, "{id} dark/light canvas should differ");
        }
        // Auto-seasonal resolves dynamically by calendar month
        assert_eq!(effective_color_theme_preset("auto_seasonal", 12), "christmas");
        assert_eq!(effective_color_theme_preset("auto_seasonal", 1), "cny");
        assert_eq!(effective_color_theme_preset("auto_seasonal", 10), "halloween");
        assert_eq!(effective_color_theme_preset("auto_seasonal", 7), "default");
        assert_eq!(effective_color_theme_preset("dracula", 6), "dracula");

        // Easter Egg surprise mode hides out-of-season holidays until unlocked
        assert_eq!(visible_seasonal_themes(12, false), vec![SeasonalTheme::Christmas]);
        assert!(visible_seasonal_themes(7, false).is_empty());
        assert_eq!(visible_seasonal_themes(7, true).len(), 6);

        // Mix-and-match title hat works on non-seasonal themes
        assert_eq!(
            resolve_title_accessory_theme("christmas", "dracula"),
            Some(SeasonalTheme::Christmas)
        );
        assert_eq!(resolve_title_accessory_theme("none", "christmas"), None);
        assert_eq!(
            resolve_title_accessory_theme("auto", "sakura"),
            Some(SeasonalTheme::Sakura)
        );
    }
}
