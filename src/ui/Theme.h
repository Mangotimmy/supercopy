#pragma once

// SuperCopy UI theme tokens.
//
// Normative source: docs/ui-redesign/02-design-system.md section 2. Every color, type size,
// spacing, radius, stroke, elevation and motion value the renderer or the layout uses comes
// from this header so the drawing code has no ad-hoc literals (contract principle 4).
//
// Header-only, constexpr where possible, no new dependencies: Win32 + Direct2D + DirectWrite
// types that the project already links.

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <d2d1.h>
#include <dwrite.h>

#include <cmath>
#include <cstdint>

namespace supercopy {
namespace ui {
namespace theme {

// ---------------------------------------------------------------------------------------------
// Color (contract 2.1)
// ---------------------------------------------------------------------------------------------

// sRGB 0xRRGGBB plus an alpha for the elevation/scrim tokens.
struct Color {
    uint32_t rgb = 0x000000;
    float alpha = 1.0f;
};

constexpr Color Rgb(uint32_t rgb, float alpha = 1.0f) noexcept {
    return Color{ rgb, alpha };
}

// Light palette - the only palette v1 selects (2.8 keeps dark as reserved slots).
constexpr Color kCanvas = Rgb(0xF3F3F3);
constexpr Color kSurface = Rgb(0xFFFFFF);
constexpr Color kSurfaceRaised = Rgb(0xFFFFFF);
constexpr Color kSurfaceSunken = Rgb(0xEDEDED);
constexpr Color kSurfaceHover = Rgb(0xF7F7F7);
constexpr Color kBorderSubtle = Rgb(0xE1E1E1);
constexpr Color kBorderControl = Rgb(0x808080);
constexpr Color kTextPrimary = Rgb(0x1B1B1B);
constexpr Color kTextSecondary = Rgb(0x5C5C5C);
constexpr Color kTextTertiary = Rgb(0x666666);
constexpr Color kTextDisabled = Rgb(0xA6A6A6);
constexpr Color kTextOnAccent = Rgb(0xFFFFFF);
constexpr Color kAccent = Rgb(0x0F6CBD);
constexpr Color kAccentHover = Rgb(0x115EA3);
constexpr Color kAccentPressed = Rgb(0x0C3B5E);
constexpr Color kAccentSubtle = Rgb(0xE5F1FB);
constexpr Color kSuccess = Rgb(0x107C10);
constexpr Color kWarning = Rgb(0x9D5D00);
constexpr Color kDanger = Rgb(0xC42B1C);
constexpr Color kDangerHover = Rgb(0xA4262C);
constexpr Color kDangerPressed = Rgb(0x8E1F1F);
constexpr Color kSelection = Rgb(0xCCE4F7);
constexpr Color kSelectionText = Rgb(0x1B1B1B);
constexpr Color kProgressTrack = Rgb(0xE1E1E1);
constexpr Color kProgressFill = Rgb(0x0F6CBD);
constexpr Color kProgressPaused = Rgb(0x9D5D00);
constexpr Color kFocusOuter = Rgb(0x000000);
constexpr Color kFocusInner = Rgb(0xFFFFFF);
constexpr Color kShadow = Rgb(0x000000, 0.10f);
constexpr Color kShadowStrong = Rgb(0x000000, 0.12f);
constexpr Color kScrim = Rgb(0x000000, 0.40f);
constexpr Color kTransparent = Rgb(0x000000, 0.0f);

// Dark palette - reserved slots only (v1 never selects them from the system).
namespace dark {
constexpr Color kCanvas = Rgb(0x1F1F1F);
constexpr Color kSurface = Rgb(0x2B2B2B);
constexpr Color kSurfaceRaised = Rgb(0x323232);
constexpr Color kSurfaceSunken = Rgb(0x181818);
constexpr Color kSurfaceHover = Rgb(0x383838);
constexpr Color kBorderSubtle = Rgb(0x3D3D3D);
constexpr Color kBorderControl = Rgb(0x8C8C8C);
constexpr Color kTextPrimary = Rgb(0xFFFFFF);
constexpr Color kTextSecondary = Rgb(0xC7C7C7);
constexpr Color kTextTertiary = Rgb(0xA0A0A0);
constexpr Color kTextDisabled = Rgb(0x6E6E6E);
constexpr Color kTextOnAccent = Rgb(0x000000);
constexpr Color kAccent = Rgb(0x4CC2FF);
constexpr Color kAccentHover = Rgb(0x6FD0FF);
constexpr Color kAccentPressed = Rgb(0x2A9FD8);
constexpr Color kAccentSubtle = Rgb(0x1B3A4B);
constexpr Color kSuccess = Rgb(0x6CCB5F);
constexpr Color kWarning = Rgb(0xFCE100);
constexpr Color kDanger = Rgb(0xFF99A4);
constexpr Color kDangerHover = Rgb(0xFFB3BC);
constexpr Color kDangerPressed = Rgb(0xE06C78);
constexpr Color kSelection = Rgb(0x264F78);
constexpr Color kSelectionText = Rgb(0xFFFFFF);
constexpr Color kProgressTrack = Rgb(0x3D3D3D);
constexpr Color kProgressFill = Rgb(0x4CC2FF);
constexpr Color kProgressPaused = Rgb(0xFCE100);
constexpr Color kFocusOuter = Rgb(0xFFFFFF);
constexpr Color kFocusInner = Rgb(0x000000);
constexpr Color kShadow = Rgb(0x000000, 0.35f);
constexpr Color kShadowStrong = Rgb(0x000000, 0.45f);
constexpr Color kScrim = Rgb(0x000000, 0.60f);
constexpr Color kTransparent = Rgb(0x000000, 0.0f);
} // namespace dark

// Semantic accessor used by the renderer instead of hard-coded RGB values.
enum class ColorToken : int {
    Canvas = 0,
    Surface,
    SurfaceRaised,
    SurfaceSunken,
    SurfaceHover,
    BorderSubtle,
    BorderControl,
    TextPrimary,
    TextSecondary,
    TextTertiary,
    TextDisabled,
    TextOnAccent,
    Accent,
    AccentHover,
    AccentPressed,
    AccentSubtle,
    Success,
    Warning,
    Danger,
    DangerHover,
    DangerPressed,
    Selection,
    SelectionText,
    ProgressTrack,
    ProgressFill,
    ProgressPaused,
    FocusOuter,
    FocusInner,
    Shadow,
    ShadowStrong,
    Scrim,
    Transparent,
    Count
};

constexpr int kColorTokenCount = static_cast<int>(ColorToken::Count);

constexpr int TokenIndex(ColorToken token) noexcept {
    return static_cast<int>(token);
}

struct Palette {
    Color colors[kColorTokenCount];

    constexpr const Color& operator[](ColorToken token) const noexcept {
        return colors[TokenIndex(token)];
    }
};

constexpr Palette MakeLightPalette() noexcept {
    Palette palette{};
    palette.colors[TokenIndex(ColorToken::Canvas)] = kCanvas;
    palette.colors[TokenIndex(ColorToken::Surface)] = kSurface;
    palette.colors[TokenIndex(ColorToken::SurfaceRaised)] = kSurfaceRaised;
    palette.colors[TokenIndex(ColorToken::SurfaceSunken)] = kSurfaceSunken;
    palette.colors[TokenIndex(ColorToken::SurfaceHover)] = kSurfaceHover;
    palette.colors[TokenIndex(ColorToken::BorderSubtle)] = kBorderSubtle;
    palette.colors[TokenIndex(ColorToken::BorderControl)] = kBorderControl;
    palette.colors[TokenIndex(ColorToken::TextPrimary)] = kTextPrimary;
    palette.colors[TokenIndex(ColorToken::TextSecondary)] = kTextSecondary;
    palette.colors[TokenIndex(ColorToken::TextTertiary)] = kTextTertiary;
    palette.colors[TokenIndex(ColorToken::TextDisabled)] = kTextDisabled;
    palette.colors[TokenIndex(ColorToken::TextOnAccent)] = kTextOnAccent;
    palette.colors[TokenIndex(ColorToken::Accent)] = kAccent;
    palette.colors[TokenIndex(ColorToken::AccentHover)] = kAccentHover;
    palette.colors[TokenIndex(ColorToken::AccentPressed)] = kAccentPressed;
    palette.colors[TokenIndex(ColorToken::AccentSubtle)] = kAccentSubtle;
    palette.colors[TokenIndex(ColorToken::Success)] = kSuccess;
    palette.colors[TokenIndex(ColorToken::Warning)] = kWarning;
    palette.colors[TokenIndex(ColorToken::Danger)] = kDanger;
    palette.colors[TokenIndex(ColorToken::DangerHover)] = kDangerHover;
    palette.colors[TokenIndex(ColorToken::DangerPressed)] = kDangerPressed;
    palette.colors[TokenIndex(ColorToken::Selection)] = kSelection;
    palette.colors[TokenIndex(ColorToken::SelectionText)] = kSelectionText;
    palette.colors[TokenIndex(ColorToken::ProgressTrack)] = kProgressTrack;
    palette.colors[TokenIndex(ColorToken::ProgressFill)] = kProgressFill;
    palette.colors[TokenIndex(ColorToken::ProgressPaused)] = kProgressPaused;
    palette.colors[TokenIndex(ColorToken::FocusOuter)] = kFocusOuter;
    palette.colors[TokenIndex(ColorToken::FocusInner)] = kFocusInner;
    palette.colors[TokenIndex(ColorToken::Shadow)] = kShadow;
    palette.colors[TokenIndex(ColorToken::ShadowStrong)] = kShadowStrong;
    palette.colors[TokenIndex(ColorToken::Scrim)] = kScrim;
    palette.colors[TokenIndex(ColorToken::Transparent)] = kTransparent;
    return palette;
}

constexpr Palette MakeDarkPalette() noexcept {
    Palette palette{};
    palette.colors[TokenIndex(ColorToken::Canvas)] = dark::kCanvas;
    palette.colors[TokenIndex(ColorToken::Surface)] = dark::kSurface;
    palette.colors[TokenIndex(ColorToken::SurfaceRaised)] = dark::kSurfaceRaised;
    palette.colors[TokenIndex(ColorToken::SurfaceSunken)] = dark::kSurfaceSunken;
    palette.colors[TokenIndex(ColorToken::SurfaceHover)] = dark::kSurfaceHover;
    palette.colors[TokenIndex(ColorToken::BorderSubtle)] = dark::kBorderSubtle;
    palette.colors[TokenIndex(ColorToken::BorderControl)] = dark::kBorderControl;
    palette.colors[TokenIndex(ColorToken::TextPrimary)] = dark::kTextPrimary;
    palette.colors[TokenIndex(ColorToken::TextSecondary)] = dark::kTextSecondary;
    palette.colors[TokenIndex(ColorToken::TextTertiary)] = dark::kTextTertiary;
    palette.colors[TokenIndex(ColorToken::TextDisabled)] = dark::kTextDisabled;
    palette.colors[TokenIndex(ColorToken::TextOnAccent)] = dark::kTextOnAccent;
    palette.colors[TokenIndex(ColorToken::Accent)] = dark::kAccent;
    palette.colors[TokenIndex(ColorToken::AccentHover)] = dark::kAccentHover;
    palette.colors[TokenIndex(ColorToken::AccentPressed)] = dark::kAccentPressed;
    palette.colors[TokenIndex(ColorToken::AccentSubtle)] = dark::kAccentSubtle;
    palette.colors[TokenIndex(ColorToken::Success)] = dark::kSuccess;
    palette.colors[TokenIndex(ColorToken::Warning)] = dark::kWarning;
    palette.colors[TokenIndex(ColorToken::Danger)] = dark::kDanger;
    palette.colors[TokenIndex(ColorToken::DangerHover)] = dark::kDangerHover;
    palette.colors[TokenIndex(ColorToken::DangerPressed)] = dark::kDangerPressed;
    palette.colors[TokenIndex(ColorToken::Selection)] = dark::kSelection;
    palette.colors[TokenIndex(ColorToken::SelectionText)] = dark::kSelectionText;
    palette.colors[TokenIndex(ColorToken::ProgressTrack)] = dark::kProgressTrack;
    palette.colors[TokenIndex(ColorToken::ProgressFill)] = dark::kProgressFill;
    palette.colors[TokenIndex(ColorToken::ProgressPaused)] = dark::kProgressPaused;
    palette.colors[TokenIndex(ColorToken::FocusOuter)] = dark::kFocusOuter;
    palette.colors[TokenIndex(ColorToken::FocusInner)] = dark::kFocusInner;
    palette.colors[TokenIndex(ColorToken::Shadow)] = dark::kShadow;
    palette.colors[TokenIndex(ColorToken::ShadowStrong)] = dark::kShadowStrong;
    palette.colors[TokenIndex(ColorToken::Scrim)] = dark::kScrim;
    palette.colors[TokenIndex(ColorToken::Transparent)] = dark::kTransparent;
    return palette;
}

inline Color SystemColor(int index) noexcept {
    const COLORREF value = GetSysColor(index);
    return Rgb((static_cast<uint32_t>(GetRValue(value)) << 16) |
               (static_cast<uint32_t>(GetGValue(value)) << 8) |
               static_cast<uint32_t>(GetBValue(value)));
}

// High contrast (contract 5.4): the system palette replaces the light palette. Not dark mode.
inline Palette HighContrastPalette() noexcept {
    const Color window = SystemColor(COLOR_WINDOW);
    const Color windowText = SystemColor(COLOR_WINDOWTEXT);
    const Color frame = SystemColor(COLOR_WINDOWFRAME);
    const Color highlight = SystemColor(COLOR_HIGHLIGHT);
    const Color highlightText = SystemColor(COLOR_HIGHLIGHTTEXT);
    const Color grayText = SystemColor(COLOR_GRAYTEXT);
    const Color shadow3d = SystemColor(COLOR_3DSHADOW);

    Palette palette{};
    const auto set = [&palette](ColorToken token, Color color) {
        palette.colors[TokenIndex(token)] = color;
    };
    set(ColorToken::Canvas, window);
    set(ColorToken::Surface, window);
    set(ColorToken::SurfaceRaised, window);
    set(ColorToken::SurfaceSunken, window);
    set(ColorToken::SurfaceHover, window);
    set(ColorToken::BorderSubtle, frame);
    set(ColorToken::BorderControl, frame);
    set(ColorToken::TextPrimary, windowText);
    set(ColorToken::TextSecondary, windowText);
    set(ColorToken::TextTertiary, windowText);
    set(ColorToken::TextDisabled, grayText);
    set(ColorToken::TextOnAccent, highlightText);
    set(ColorToken::Accent, highlight);
    set(ColorToken::AccentHover, highlight);
    set(ColorToken::AccentPressed, highlight);
    set(ColorToken::AccentSubtle, window);
    set(ColorToken::Success, windowText);
    set(ColorToken::Warning, windowText);
    set(ColorToken::Danger, windowText);
    set(ColorToken::DangerHover, highlight);
    set(ColorToken::DangerPressed, highlight);
    set(ColorToken::Selection, highlight);
    set(ColorToken::SelectionText, highlightText);
    set(ColorToken::ProgressTrack, shadow3d);
    set(ColorToken::ProgressFill, highlight);
    set(ColorToken::ProgressPaused, highlight);
    set(ColorToken::FocusOuter, highlight);
    set(ColorToken::FocusInner, window);
    set(ColorToken::Shadow, kTransparent);
    set(ColorToken::ShadowStrong, kTransparent);
    set(ColorToken::Scrim, kTransparent);
    set(ColorToken::Transparent, kTransparent);
    return palette;
}

inline D2D1_COLOR_F ToD2D1(const Color& color) noexcept {
    return D2D1::ColorF(color.rgb, color.alpha);
}

// ---------------------------------------------------------------------------------------------
// Typography (contract 2.2). Sizes and line heights are DIPs.
// ---------------------------------------------------------------------------------------------

constexpr wchar_t kFontFamilyVariable[] = L"Segoe UI Variable Text";
constexpr wchar_t kFontFamilyFallback[] = L"Segoe UI";

struct TextStyle {
    float size = 14.0f;
    float lineHeight = 18.0f;
    DWRITE_FONT_WEIGHT weight = DWRITE_FONT_WEIGHT_NORMAL;
};

constexpr TextStyle kTextDisplay{ 20.0f, 24.0f, DWRITE_FONT_WEIGHT_SEMI_BOLD };
constexpr TextStyle kTextTitle{ 16.0f, 20.0f, DWRITE_FONT_WEIGHT_SEMI_BOLD };
constexpr TextStyle kTextBody{ 14.0f, 18.0f, DWRITE_FONT_WEIGHT_NORMAL };
constexpr TextStyle kTextBodyStrong{ 14.0f, 18.0f, DWRITE_FONT_WEIGHT_SEMI_BOLD };
constexpr TextStyle kTextCaption{ 12.0f, 16.0f, DWRITE_FONT_WEIGHT_NORMAL };
constexpr TextStyle kTextCaptionStrong{ 12.0f, 16.0f, DWRITE_FONT_WEIGHT_SEMI_BOLD };
constexpr TextStyle kTextMicro{ 11.0f, 14.0f, DWRITE_FONT_WEIGHT_NORMAL };

// Weights are restricted to 400/600; no synthesized bold (contract 2.2).

// ---------------------------------------------------------------------------------------------
// Spacing (contract 2.3). No other spacing value is allowed; compose from these.
// ---------------------------------------------------------------------------------------------

constexpr float kSpace1 = 4.0f;
constexpr float kSpace2 = 8.0f;
constexpr float kSpace3 = 12.0f;
constexpr float kSpace4 = 16.0f;
constexpr float kSpace5 = 24.0f;
constexpr float kSpace6 = 32.0f;

// ---------------------------------------------------------------------------------------------
// Radius (contract 2.4)
// ---------------------------------------------------------------------------------------------

constexpr float kRadiusSm = 4.0f;
constexpr float kRadiusMd = 6.0f;
constexpr float kRadiusLg = 8.0f;

// ---------------------------------------------------------------------------------------------
// Stroke (contract 2.5)
// ---------------------------------------------------------------------------------------------

constexpr float kStrokeControl = 1.0f;
constexpr float kStrokeDivider = 1.0f;
constexpr float kStrokeFocus = 2.0f;
constexpr float kStrokeFocusInner = 1.0f;
constexpr float kStrokeSelectedBar = 3.0f;
constexpr float kStrokeProgress = 0.0f;
// Vector glyphs use a 2-DIP stroke (check path 3.5, stepper glyphs 3.7).
constexpr float kStrokeGlyph = 2.0f;

// ---------------------------------------------------------------------------------------------
// Elevation (contract 2.6). Hard offset shadows; D2D 1.0 has no blur.
// ---------------------------------------------------------------------------------------------

constexpr float kElevation1OffsetY = 2.0f;
constexpr float kElevation2OffsetY = 4.0f;

// ---------------------------------------------------------------------------------------------
// Motion (contract 2.7)
// ---------------------------------------------------------------------------------------------

constexpr int kMotionFastMs = 90;
constexpr int kMotionNormalMs = 150;
constexpr int kMotionSlowMs = 200;
constexpr int kMotionNoneMs = 0;

constexpr float kEaseStandardX1 = 0.2f;
constexpr float kEaseStandardY1 = 0.0f;
constexpr float kEaseStandardX2 = 0.0f;
constexpr float kEaseStandardY2 = 1.0f;
constexpr float kEaseEnterX1 = 0.4f;
constexpr float kEaseEnterY1 = 0.0f;
constexpr float kEaseEnterX2 = 1.0f;
constexpr float kEaseEnterY2 = 1.0f;

constexpr int MotionDuration(bool reducedMotion, int durationMs) noexcept {
    return reducedMotion ? kMotionNoneMs : durationMs;
}

inline float Clamp01(float value) noexcept {
    return value <= 0.0f ? 0.0f : (value >= 1.0f ? 1.0f : value);
}

inline float Lerp(float from, float to, float t) noexcept {
    return from + (to - from) * Clamp01(t);
}

inline float BezierComponent(float t, float p1, float p2) noexcept {
    const float u = 1.0f - t;
    return 3.0f * u * u * t * p1 + 3.0f * u * t * t * p2 + t * t * t;
}

// Solves x(t) = x for the CSS cubic-bezier(x1, y1, x2, y2) curve and returns y(t).
// Used by the UI transition timer; the renderer itself draws resolved states.
inline float CubicBezierEase(float x, float x1, float y1, float x2, float y2) noexcept {
    if (x <= 0.0f) {
        return 0.0f;
    }
    if (x >= 1.0f) {
        return 1.0f;
    }
    float low = 0.0f;
    float high = 1.0f;
    float t = x;
    for (int iteration = 0; iteration < 24; ++iteration) {
        if (BezierComponent(t, x1, x2) < x) {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) * 0.5f;
    }
    return BezierComponent(t, y1, y2);
}

inline float EaseStandard(float t) noexcept {
    return CubicBezierEase(t, kEaseStandardX1, kEaseStandardY1, kEaseStandardX2, kEaseStandardY2);
}

inline float EaseEnter(float t) noexcept {
    return CubicBezierEase(t, kEaseEnterX1, kEaseEnterY1, kEaseEnterX2, kEaseEnterY2);
}

// ---------------------------------------------------------------------------------------------
// Component metrics (contract 3.x / 4.2)
// ---------------------------------------------------------------------------------------------

constexpr float kCommandRowHeight = 44.0f;
constexpr float kButtonHeight = 32.0f;
constexpr float kPrimaryActionHeight = 36.0f;
constexpr float kRowHeight = 32.0f;
constexpr float kListHeaderHeight = 36.0f;
constexpr float kStatusStripHeight = 104.0f;
constexpr float kContentInset = 12.0f;
constexpr float kCardPadding = 8.0f;
constexpr float kFieldPadding = 12.0f;
constexpr float kButtonPadding = 16.0f;
constexpr float kMinHitTarget = 32.0f;

constexpr float kCheckboxSize = 20.0f;
constexpr float kCheckboxLabelGap = 8.0f;

constexpr float kSegmentedHeight = 32.0f;
constexpr float kSegmentGap = 4.0f;

constexpr float kStepperButtonWidth = 32.0f;
constexpr float kStepperValueWidth = 64.0f;
constexpr float kStepperWidth = 128.0f;
constexpr float kStepperMax = 32.0f;

constexpr float kProgressTrackHeight = 8.0f;
constexpr float kProgressCellHeight = 6.0f;
constexpr float kProgressPercentWidth = 28.0f;
constexpr float kProgressCellReserve = 36.0f; // track width = cell width - reserve
constexpr float kScrollbarWidth = 4.0f;
constexpr float kScrollbarInset = 6.0f;

constexpr float kGlyphSize = 12.0f;

// List columns (contract 3.8 / 4.2).
constexpr float kListCompactBreakpoint = 640.0f;
constexpr float kColumnWidthSizeWide = 88.0f;
constexpr float kColumnWidthSizeCompact = 72.0f;
constexpr float kColumnWidthStateWide = 96.0f;
constexpr float kColumnWidthStateCompact = 80.0f;
constexpr float kColumnWidthProgressWide = 120.0f;
constexpr float kColumnWidthProgressCompact = 96.0f;
constexpr float kColumnGapWide = 12.0f;
constexpr float kColumnGapCompact = 8.0f;

// Source / destination form (contract 3.4).
constexpr float kSourceFieldTwoLineMinHeight = 50.0f;
constexpr float kSourceLineGap = 2.0f;
constexpr float kListHeaderTextTop = 10.0f;

// Options rail (contract 3.9): "If exists" caption sits 68 DIP below the card top.
constexpr float kRailPolicyCaptionTop = 68.0f;

// Segmented control: 2-DIP inset between the container border and the segment track (3.6).
constexpr float kSegmentInset = 2.0f;

// Pre-t4 compatibility metrics for the legacy Advanced panel only (removed by the layout
// rewrite). They reproduce the existing MainWindow geometry and are not design tokens.
constexpr float kLegacyLabelColumnWidth = 82.0f;
constexpr float kLegacyLabelGap = 6.0f;
constexpr float kLegacyStateHeight = 24.0f;
constexpr float kLegacyDetailGap = 2.0f;

// Empty state (contract 3.8): max 360 DIP wide, title 28, body 44.
constexpr float kEmptyStateMaxWidth = 360.0f;
constexpr float kEmptyStateTitleHeight = 28.0f;
constexpr float kEmptyStateBodyHeight = 44.0f;
constexpr float kEmptyStateMinHeightForBody = 160.0f;
constexpr float kEmptyStateMinHeightForTitle = 96.0f;

// Command-row selection summary (contract 4.2): 360 DIP wide at 880, hidden when narrow.
constexpr float kCommandRowSummaryMinWidth = 736.0f;

// ---------------------------------------------------------------------------------------------
// Geometry helpers (all DIPs; convert to pixels only for native HWND rectangles)
// ---------------------------------------------------------------------------------------------

constexpr D2D1_RECT_F Rect(float left, float top, float right, float bottom) noexcept {
    return D2D1_RECT_F{ left, top, right, bottom };
}

constexpr float Width(const D2D1_RECT_F& rect) noexcept {
    return rect.right - rect.left;
}

constexpr float Height(const D2D1_RECT_F& rect) noexcept {
    return rect.bottom - rect.top;
}

constexpr bool IsEmpty(const D2D1_RECT_F& rect) noexcept {
    return rect.right <= rect.left || rect.bottom <= rect.top;
}

constexpr D2D1_RECT_F Inset(const D2D1_RECT_F& rect, float amount) noexcept {
    return Rect(rect.left + amount, rect.top + amount, rect.right - amount, rect.bottom - amount);
}

constexpr bool Contains(const D2D1_RECT_F& rect, float x, float y) noexcept {
    return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

// Px(dip) = lround(dip * dpi / 96) for HWND/native rectangles (contract 4.4).
inline int Px(float dip, UINT dpi) noexcept {
    return static_cast<int>(std::lround(dip * static_cast<float>(dpi == 0 ? 96 : dpi) / 96.0f));
}

inline float DipToPx(float dip, UINT dpi) noexcept {
    return dip * static_cast<float>(dpi == 0 ? 96 : dpi) / 96.0f;
}

} // namespace theme
} // namespace ui
} // namespace supercopy
