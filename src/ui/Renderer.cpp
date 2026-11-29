#include "Renderer.h"

#include <algorithm>
#include <cmath>
#include <cstdio>

namespace supercopy {
namespace ui {

namespace {

using theme::ColorToken;

D2D1_RECT_F Rect(float left, float top, float right, float bottom) {
    return theme::Rect(left, top, right, bottom);
}

D2D1_RECT_F Inset(const D2D1_RECT_F& rect, float amount) {
    return theme::Inset(rect, amount);
}

float Width(const D2D1_RECT_F& rect) {
    return theme::Width(rect);
}

float Height(const D2D1_RECT_F& rect) {
    return theme::Height(rect);
}

bool IsEmpty(const D2D1_RECT_F& rect) {
    return theme::IsEmpty(rect);
}

float Clamp01(float value) {
    return theme::Clamp01(value);
}

// Column x-ranges shared by the header and the rows so the two can never drift apart.
struct Columns {
    D2D1_RECT_F name{};
    D2D1_RECT_F size{};
    D2D1_RECT_F state{};
    D2D1_RECT_F progress{};
};

Columns ResolveColumns(const Layout& layout, const D2D1_RECT_F& frame) {
    Columns columns{};
    if (!IsEmpty(layout.listHeaderName) && !IsEmpty(layout.listHeaderSize) &&
        !IsEmpty(layout.listHeaderState) && !IsEmpty(layout.listHeaderProgress)) {
        columns.name = layout.listHeaderName;
        columns.size = layout.listHeaderSize;
        columns.state = layout.listHeaderState;
        columns.progress = layout.listHeaderProgress;
        return columns;
    }

    // Derived from the frame exactly as contract 3.8/4.2 specifies.
    const bool wide = Width(frame) >= theme::kListCompactBreakpoint;
    const float pad = theme::kContentInset;
    const float gap = wide ? theme::kColumnGapWide : theme::kColumnGapCompact;
    const float sizeWidth = wide ? theme::kColumnWidthSizeWide : theme::kColumnWidthSizeCompact;
    const float stateWidth = wide ? theme::kColumnWidthStateWide : theme::kColumnWidthStateCompact;
    const float progressWidth =
        wide ? theme::kColumnWidthProgressWide : theme::kColumnWidthProgressCompact;

    float right = frame.right - pad;
    columns.progress = Rect(right - progressWidth, frame.top, right, frame.bottom);
    right -= progressWidth + gap;
    columns.state = Rect(right - stateWidth, frame.top, right, frame.bottom);
    right -= stateWidth + gap;
    columns.size = Rect(right - sizeWidth, frame.top, right, frame.bottom);
    right -= sizeWidth + gap;
    columns.name = Rect(frame.left + pad, frame.top, right, frame.bottom);
    return columns;
}

struct ButtonVisual {
    ColorToken fill = ColorToken::Transparent;
    ColorToken border = ColorToken::Transparent;
    ColorToken text = ColorToken::TextPrimary;
};

// Exact button colors from contract 3.3.
ButtonVisual VisualFor(ButtonKind kind, UiState state) {
    switch (kind) {
    case ButtonKind::Primary:
        switch (state) {
        case UiState::Hover: return { ColorToken::AccentHover, ColorToken::AccentHover, ColorToken::TextOnAccent };
        case UiState::Pressed: return { ColorToken::AccentPressed, ColorToken::AccentPressed, ColorToken::TextOnAccent };
        case UiState::Disabled: return { ColorToken::SurfaceSunken, ColorToken::BorderSubtle, ColorToken::TextDisabled };
        default: return { ColorToken::Accent, ColorToken::Accent, ColorToken::TextOnAccent };
        }
    case ButtonKind::Secondary:
        switch (state) {
        case UiState::Hover:
        case UiState::Pressed: return { ColorToken::SurfaceSunken, ColorToken::BorderControl, ColorToken::TextPrimary };
        case UiState::Disabled: return { ColorToken::Surface, ColorToken::BorderSubtle, ColorToken::TextDisabled };
        default: return { ColorToken::Surface, ColorToken::BorderControl, ColorToken::TextPrimary };
        }
    case ButtonKind::Tertiary:
        switch (state) {
        case UiState::Hover:
        case UiState::Pressed: return { ColorToken::AccentSubtle, ColorToken::Transparent, ColorToken::TextPrimary };
        case UiState::Disabled: return { ColorToken::Transparent, ColorToken::Transparent, ColorToken::TextDisabled };
        default: return { ColorToken::Transparent, ColorToken::Transparent, ColorToken::TextSecondary };
        }
    case ButtonKind::Danger:
        switch (state) {
        case UiState::Hover: return { ColorToken::DangerHover, ColorToken::DangerHover, ColorToken::TextOnAccent };
        case UiState::Pressed: return { ColorToken::DangerPressed, ColorToken::DangerPressed, ColorToken::TextOnAccent };
        case UiState::Disabled: return { ColorToken::SurfaceSunken, ColorToken::BorderSubtle, ColorToken::TextDisabled };
        default: return { ColorToken::Danger, ColorToken::Danger, ColorToken::TextOnAccent };
        }
    }
    return ButtonVisual{};
}

std::wstring PercentText(float fraction) {
    wchar_t buffer[8]{};
    const int percent = static_cast<int>(std::lround(Clamp01(fraction) * 100.0f));
    swprintf_s(buffer, L"%d%%", percent);
    return std::wstring(buffer);
}

int ModeIndexFromHit(UiHit hit) {
    switch (hit) {
    case UiHit::RailModeCopy: return 0;
    case UiHit::RailModeMove: return 1;
    default: return -1;
    }
}

int PolicyIndexFromHit(UiHit hit) {
    switch (hit) {
    case UiHit::RailPolicyOverwrite: return 0;
    case UiHit::RailPolicySkip: return 1;
    case UiHit::RailPolicyRename: return 2;
    default: return -1;
    }
}

// RAII clip/transform guards: an exception inside a region must not leave the render target
// with a leaked clip or transform for the next frame (UI-15).
class AxisClip {
public:
    AxisClip(ID2D1RenderTarget* target, const D2D1_RECT_F& rect) : m_target(target) {
        if (m_target != nullptr && !IsEmpty(rect)) {
            m_target->PushAxisAlignedClip(rect, D2D1_ANTIALIAS_MODE_ALIASED);
            m_active = true;
        }
    }
    ~AxisClip() {
        if (m_active && m_target != nullptr) {
            m_target->PopAxisAlignedClip();
        }
    }
    AxisClip(const AxisClip&) = delete;
    AxisClip& operator=(const AxisClip&) = delete;

private:
    ID2D1RenderTarget* m_target = nullptr;
    bool m_active = false;
};

class TransformScope {
public:
    TransformScope(ID2D1RenderTarget* target, const D2D1_MATRIX_3X2_F& transform)
        : m_target(target) {
        if (m_target != nullptr) {
            m_target->SetTransform(transform);
        }
    }
    ~TransformScope() {
        if (m_target != nullptr) {
            m_target->SetTransform(D2D1::Matrix3x2F::Identity());
        }
    }
    TransformScope(const TransformScope&) = delete;
    TransformScope& operator=(const TransformScope&) = delete;

private:
    ID2D1RenderTarget* m_target = nullptr;
};

std::wstring DetailText(const UiModel& model) {
    if (!model.progressDetail.empty()) {
        return model.progressDetail;
    }
    // Legacy compatibility: MainWindow still fills the separate status/speed/ETA strings.
    std::wstring detail;
    const auto append = [&detail](const std::wstring& part) {
        if (part.empty()) {
            return;
        }
        if (!detail.empty()) {
            detail += L" \u00B7 ";
        }
        detail += part;
    };
    append(model.statusText);
    append(model.speedText);
    append(model.etaText);
    return detail;
}

} // namespace

Renderer::Renderer() = default;
Renderer::~Renderer() = default;

bool Renderer::Initialize() {
    if (!m_factory &&
        FAILED(D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, m_factory.GetAddressOf()))) {
        return false;
    }

    if (!m_writeFactory) {
        IUnknown* writeFactoryUnknown = nullptr;
        const HRESULT writeHr = DWriteCreateFactory(
            DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory), &writeFactoryUnknown);
        if (FAILED(writeHr) || writeFactoryUnknown == nullptr) {
            return false;
        }
        m_writeFactory.Attach(static_cast<IDWriteFactory*>(writeFactoryUnknown));
    }

    // Round caps/joins for the code-drawn check and stepper glyphs (contract 3.5/3.7).
    if (!m_roundStroke) {
        const D2D1_STROKE_STYLE_PROPERTIES properties = D2D1::StrokeStyleProperties(
            D2D1_CAP_STYLE_ROUND, D2D1_CAP_STYLE_ROUND, D2D1_CAP_STYLE_ROUND,
            D2D1_LINE_JOIN_ROUND);
        if (FAILED(m_factory->CreateStrokeStyle(properties, nullptr, 0,
                                                m_roundStroke.GetAddressOf()))) {
            return false;
        }
    }

    return EnsureTextFormats();
}

HRESULT Renderer::CreateTextFormat(const theme::TextStyle& style, bool wrap,
                                   DWRITE_TEXT_ALIGNMENT align,
                                   IDWriteTextFormat** outFormat) const {
    if (!m_writeFactory || outFormat == nullptr) {
        return E_POINTER;
    }
    ComPtr<IDWriteTextFormat> format;
    HRESULT hr = m_writeFactory->CreateTextFormat(
        m_fontFamily.c_str(), nullptr, style.weight, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL, style.size, L"en-us", format.GetAddressOf());
    if (FAILED(hr)) {
        return hr;
    }
    format->SetTextAlignment(align);
    format->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
    format->SetWordWrapping(wrap ? DWRITE_WORD_WRAPPING_WRAP : DWRITE_WORD_WRAPPING_NO_WRAP);
    *outFormat = format.Detach();
    return S_OK;
}

bool Renderer::EnsureTextFormats() {
    if (m_formats[static_cast<int>(FontRole::Body)][static_cast<int>(TextAlign::Leading)]) {
        return true;
    }
    if (!m_writeFactory) {
        m_lastError = E_FAIL;
        return false;
    }

    // Family selection is a one-time check (contract 2.2): Segoe UI Variable Text when the
    // system collection has it, Segoe UI otherwise. No IDWriteFontFallback (Win8.1+).
    if (m_fontFamily.empty()) {
        m_fontFamily = theme::kFontFamilyFallback;
        ComPtr<IDWriteFontCollection> collection;
        if (SUCCEEDED(m_writeFactory->GetSystemFontCollection(collection.GetAddressOf(), FALSE)) &&
            collection) {
            UINT32 familyIndex = 0;
            BOOL exists = FALSE;
            if (SUCCEEDED(collection->FindFamilyName(theme::kFontFamilyVariable, &familyIndex,
                                                     &exists)) &&
                exists != FALSE) {
                m_fontFamily = theme::kFontFamilyVariable;
            }
        }
    }

    const theme::TextStyle styles[kFontRoleCount] = {
        theme::kTextDisplay,
        theme::kTextTitle,
        theme::kTextBody,
        theme::kTextBody,
        theme::kTextBodyStrong,
        theme::kTextCaption,
        theme::kTextCaptionStrong,
        theme::kTextMicro,
    };
    const DWRITE_TEXT_ALIGNMENT aligns[kTextAlignCount] = {
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    };

    // Create every format into locals and publish only when all succeeded, so a partial
    // failure can never leave a usable-looking cache (UI-7).
    ComPtr<IDWriteTextFormat> created[kFontRoleCount][kTextAlignCount];
    HRESULT hr = S_OK;
    for (int role = 0; role < kFontRoleCount && SUCCEEDED(hr); ++role) {
        const bool wrap = role == static_cast<int>(FontRole::BodyWrap);
        for (int align = 0; align < kTextAlignCount && SUCCEEDED(hr); ++align) {
            hr = CreateTextFormat(styles[role], wrap, aligns[align],
                                  created[role][align].GetAddressOf());
        }
    }
    if (FAILED(hr)) {
        m_lastError = hr;
        return false;
    }
    for (int role = 0; role < kFontRoleCount; ++role) {
        for (int align = 0; align < kTextAlignCount; ++align) {
            m_formats[role][align] = std::move(created[role][align]);
        }
    }

    // Tabular figures for numeric text (contract 2.2). If the feature is unavailable the
    // renderer keeps proportional digits rather than switching fonts.
    if (!m_tabularFigures) {
        ComPtr<IDWriteTypography> typography;
        if (SUCCEEDED(m_writeFactory->CreateTypography(typography.GetAddressOf())) && typography) {
            const DWRITE_FONT_FEATURE feature{ DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, 1 };
            if (SUCCEEDED(typography->AddFontFeature(feature))) {
                m_tabularFigures = std::move(typography);
            }
        }
    }

    if (!m_ellipsisBody) {
        IDWriteTextFormat* body = Format(FontRole::Body, TextAlign::Leading);
        if (body != nullptr) {
            (void)m_writeFactory->CreateEllipsisTrimmingSign(body, m_ellipsisBody.GetAddressOf());
        }
    }
    if (!m_ellipsisCaption) {
        IDWriteTextFormat* caption = Format(FontRole::Caption, TextAlign::Leading);
        if (caption != nullptr) {
            (void)m_writeFactory->CreateEllipsisTrimmingSign(caption,
                                                             m_ellipsisCaption.GetAddressOf());
        }
    }
    return true;
}

void Renderer::OnSize(UINT pixelWidth, UINT pixelHeight) {
    m_pixelWidth = pixelWidth;
    m_pixelHeight = pixelHeight;
    if (!m_renderTarget) {
        return;
    }
    if (pixelWidth == 0 || pixelHeight == 0) {
        m_renderTarget.Reset();
        m_brushesReady = false;
        return;
    }
    const HRESULT hr = m_renderTarget->Resize(D2D1::SizeU(pixelWidth, pixelHeight));
    if (hr == D2DERR_RECREATE_TARGET) {
        // Recoverable device loss: drop the target and let the next paint re-create it (UI-6).
        m_renderTarget.Reset();
        m_brushesReady = false;
        return;
    }
    if (FAILED(hr)) {
        m_renderTarget.Reset();
        m_brushesReady = false;
        m_lastError = hr;
        return;
    }
    m_renderTarget->SetDpi(static_cast<float>(m_dpi), static_cast<float>(m_dpi));
}

void Renderer::OnDpiChanged(UINT dpi, HWND hwnd) {
    m_dpi = dpi == 0 ? 96 : dpi;
    if (m_renderTarget) {
        m_renderTarget->SetDpi(static_cast<float>(m_dpi), static_cast<float>(m_dpi));
    }
    RECT client{};
    if (hwnd != nullptr && GetClientRect(hwnd, &client) != FALSE) {
        OnSize(static_cast<UINT>(client.right - client.left),
               static_cast<UINT>(client.bottom - client.top));
    }
}

void Renderer::ReleaseDeviceResources() {
    // Device-dependent objects only. The DirectWrite text formats, typography and trimming
    // signs are device-independent and DIP-based, so they survive device loss (UI-14).
    m_renderTarget.Reset();
    for (int index = 0; index < 3; ++index) {
        m_brushes[index] = BrushSet{};
    }
    m_brushesReady = false;
    m_activeBrushes = nullptr;
}

D2D1_POINT_2F Renderer::PixelToDip(POINT pixel) const {
    const float scale = static_cast<float>(m_dpi) / 96.0f;
    const float divisor = scale > 0.0f ? scale : 1.0f;
    return D2D1::Point2F(static_cast<float>(pixel.x) / divisor,
                         static_cast<float>(pixel.y) / divisor);
}

bool Renderer::EnsureRenderTarget(HWND hwnd) {
    // Recomputed on every path so a stale "no client area" flag can never mask a real failure
    // or turn a real failure into a skipped frame (N3).
    m_noClientArea = false;
    if (!EnsureTextFormats()) {
        if (SUCCEEDED(m_lastError)) {
            m_lastError = E_FAIL;
        }
        return false;
    }
    if (m_renderTarget) {
        return true;
    }

    RECT client{};
    if (GetClientRect(hwnd, &client) == FALSE) {
        m_lastError = HRESULT_FROM_WIN32(GetLastError());
        return false;
    }
    m_pixelWidth = static_cast<UINT>(client.right - client.left);
    m_pixelHeight = static_cast<UINT>(client.bottom - client.top);
    if (m_pixelWidth == 0 || m_pixelHeight == 0) {
        // Deliberate skip: minimized/zero-size client area is not a renderer failure.
        m_noClientArea = true;
        return false;
    }

    const D2D1_RENDER_TARGET_PROPERTIES properties = D2D1::RenderTargetProperties();
    const D2D1_HWND_RENDER_TARGET_PROPERTIES hwndProperties = D2D1::HwndRenderTargetProperties(
        hwnd, D2D1::SizeU(m_pixelWidth, m_pixelHeight), D2D1_PRESENT_OPTIONS_NONE);
    HRESULT hr = m_factory->CreateHwndRenderTarget(properties, hwndProperties,
                                                   m_renderTarget.GetAddressOf());
    if (FAILED(hr)) {
        m_renderTarget.Reset();
        m_lastError = hr;
        return false;
    }
    m_renderTarget->SetDpi(static_cast<float>(m_dpi), static_cast<float>(m_dpi));
    m_brushesReady = false;
    return true;
}

bool Renderer::EnsureBrushes() {
    if (m_brushesReady) {
        return true;
    }
    if (!m_renderTarget) {
        m_lastError = E_FAIL;
        return false;
    }

    const theme::Palette palettes[3] = {
        theme::MakeLightPalette(),
        theme::MakeDarkPalette(),
        theme::HighContrastPalette(),
    };
    for (int index = 0; index < 3; ++index) {
        m_paletteColors[index] = palettes[index];
        BrushSet set;
        for (int token = 0; token < theme::kColorTokenCount; ++token) {
            const HRESULT hr = m_renderTarget->CreateSolidColorBrush(
                theme::ToD2D1(palettes[index].colors[token]),
                set.brushes[token].GetAddressOf());
            if (FAILED(hr)) {
                m_lastError = hr;
                m_brushesReady = false;
                for (int reset = 0; reset < 3; ++reset) {
                    m_brushes[reset] = BrushSet{};
                }
                return false;
            }
        }
        m_brushes[index] = std::move(set);
    }
    m_brushesReady = true;
    return true;
}

IDWriteTextFormat* Renderer::Format(FontRole role, TextAlign align) const noexcept {
    const int roleIndex = static_cast<int>(role);
    const int alignIndex = static_cast<int>(align);
    if (roleIndex < 0 || roleIndex >= kFontRoleCount || alignIndex < 0 ||
        alignIndex >= kTextAlignCount) {
        return nullptr;
    }
    return m_formats[roleIndex][alignIndex].Get();
}

IDWriteInlineObject* Renderer::TrimmingSign(FontRole role) const noexcept {
    if (role == FontRole::Caption || role == FontRole::CaptionStrong || role == FontRole::Micro) {
        return m_ellipsisCaption.Get();
    }
    return m_ellipsisBody.Get();
}

ID2D1SolidColorBrush* Renderer::Brush(theme::ColorToken token) const noexcept {
    return m_activeBrushes != nullptr ? m_activeBrushes->Get(token) : nullptr;
}

const Renderer::BrushSet& Renderer::ActiveBrushes(const UiModel& model) const noexcept {
    const int index = model.highContrast ? 2 : (model.theme == ThemeMode::Dark ? 1 : 0);
    return m_brushes[index];
}

HRESULT Renderer::Draw(HWND hwnd, const Layout& layout, const UiModel& model,
                       const IRowSource& rows) {
    if (!m_factory || !m_writeFactory) {
        m_lastError = E_FAIL;
        return m_lastError;
    }
    if (FAILED(m_injectedFailure)) {
        // Test-only path: lets the self-test prove that a renderer failure is reported and
        // that --selftest exits non-zero. Inert unless explicitly enabled.
        m_lastError = m_injectedFailure;
        return m_lastError;
    }
    if (!EnsureRenderTarget(hwnd)) {
        return m_noClientArea ? S_FALSE : (FAILED(m_lastError) ? m_lastError : E_FAIL);
    }
    if (!EnsureBrushes()) {
        return FAILED(m_lastError) ? m_lastError : E_FAIL;
    }

    const int paletteIndex = model.highContrast ? 2 : (model.theme == ThemeMode::Dark ? 1 : 0);
    m_activeBrushes = &ActiveBrushes(model);
    m_highContrast = model.highContrast;

    m_renderTarget->BeginDraw();
    // A leaked clip/transform from an abandoned frame must never persist.
    m_renderTarget->SetTransform(D2D1::Matrix3x2F::Identity());
    m_renderTarget->Clear(
        theme::ToD2D1(m_paletteColors[paletteIndex][theme::ColorToken::Canvas]));

    try {
        DrawCommandRow(layout, model);
        DrawForm(layout, model);
        DrawList(layout, model, rows);
        DrawOptionsRail(layout, model);
        DrawLegacyAdvanced(layout, model);
        DrawStatusStrip(layout, model);
    } catch (...) {
        // Never let a throw skip EndDraw and corrupt the D2D batch (UI-15).
        (void)m_renderTarget->EndDraw();
        m_lastError = E_FAIL;
        return m_lastError;
    }

    const HRESULT hr = m_renderTarget->EndDraw();
    if (hr == D2DERR_RECREATE_TARGET) {
        ReleaseDeviceResources();
        return hr;
    }
    if (FAILED(hr)) {
        m_lastError = hr;
        return hr;
    }

    // A fully successful frame clears a previously recorded transient error (UI-6).
    m_lastError = S_OK;
    return S_OK;
}

void Renderer::DrawCommandRow(const Layout& layout, const UiModel& model) {
    const D2D1_RECT_F row =
        !IsEmpty(layout.commandRow) ? layout.commandRow : layout.toolbar;
    if (!IsEmpty(row)) {
        FillRect(Rect(row.left, row.bottom - theme::kStrokeDivider, row.right, row.bottom),
                 Brush(ColorToken::BorderSubtle));
    }

    DrawButton(layout.addFiles, L"Add Files", ButtonKind::Secondary,
               StateFor(UiHit::AddFiles, model.canAdd, model),
               IsFocused(UiHit::AddFiles, model), model.canAdd);
    DrawButton(layout.addFolder, L"Add Folder", ButtonKind::Secondary,
               StateFor(UiHit::AddFolder, model.canAdd, model),
               IsFocused(UiHit::AddFolder, model), model.canAdd);
    DrawButton(layout.removeButton, L"Remove", ButtonKind::Tertiary,
               StateFor(UiHit::Remove, model.canRemove, model),
               IsFocused(UiHit::Remove, model), model.canRemove);
    DrawButton(layout.clearButton, L"Clear", ButtonKind::Tertiary,
               StateFor(UiHit::Clear, model.canClear, model),
               IsFocused(UiHit::Clear, model), model.canClear);

    const std::wstring& summary =
        model.selectionSummary.empty() ? model.selectionText : model.selectionSummary;
    float summaryLeft = 0.0f;
    float summaryRight = 0.0f;
    float summaryTop = 0.0f;
    bool showSummary = false;
    if (!IsEmpty(layout.commandRow) && Width(layout.commandRow) >= theme::kCommandRowSummaryMinWidth) {
        summaryLeft = layout.clearButton.right + theme::kSpace4;
        summaryRight = layout.commandRow.right;
        summaryTop = layout.commandRow.top +
                     (Height(layout.commandRow) - theme::kTextCaption.lineHeight) * 0.5f;
        showSummary = summaryLeft < summaryRight;
    } else if (!IsEmpty(layout.toolbar)) {
        summaryLeft = layout.clearButton.right + theme::kSpace4;
        summaryRight = layout.toolbar.right - theme::kSpace4;
        summaryTop = layout.toolbar.top +
                     (Height(layout.toolbar) - theme::kTextCaption.lineHeight) * 0.5f;
        showSummary = summaryLeft < summaryRight;
    }
    if (showSummary) {
        DrawString(summary, FontRole::Caption, TextAlign::Trailing,
                   Rect(summaryLeft, summaryTop, summaryRight,
                        summaryTop + theme::kTextCaption.lineHeight),
                   ColorToken::TextSecondary, true, true);
    }
}

void Renderer::DrawForm(const Layout& layout, const UiModel& model) {
    if (!IsEmpty(layout.sourceLabel)) {
        DrawString(L"Source", FontRole::BodyStrong, TextAlign::Leading, layout.sourceLabel,
                   ColorToken::TextPrimary, true);
    }
    if (!IsEmpty(layout.sourceField)) {
        const bool focused = IsFocused(UiHit::SourceField, model);
        FillRoundRect(layout.sourceField, theme::kRadiusMd, Brush(ColorToken::Surface));
        // Read-only source field: focus is a 2-DIP accent ring (contract 3.4).
        StrokeRoundRect(layout.sourceField, theme::kRadiusMd,
                        Brush(focused ? ColorToken::Accent : ColorToken::BorderControl),
                        focused ? theme::kStrokeFocus : theme::kStrokeControl);
        const float pad = theme::kFieldPadding;
        const D2D1_RECT_F content =
            Inset(layout.sourceField, theme::kStrokeControl);
        if (Height(layout.sourceField) >= theme::kSourceFieldTwoLineMinHeight) {
            DrawString(model.sourceSummary, FontRole::BodyStrong, TextAlign::Leading,
                       Rect(content.left + pad, content.top + theme::kSpace2,
                            content.right - pad,
                            content.top + theme::kSpace2 + theme::kTextBody.lineHeight),
                       ColorToken::TextPrimary, true, true);
            DrawString(model.sourceHint, FontRole::Caption, TextAlign::Leading,
                       Rect(content.left + pad,
                            content.top + theme::kSpace2 + theme::kTextBody.lineHeight + theme::kSourceLineGap,
                            content.right - pad,
                            content.top + theme::kSpace2 + theme::kTextBody.lineHeight +
                                theme::kSourceLineGap + theme::kTextCaption.lineHeight),
                       ColorToken::TextTertiary, true);
        } else {
            DrawString(model.sourceSummary, FontRole::BodyStrong, TextAlign::Leading,
                       Rect(content.left + pad, content.top, content.right - pad, content.bottom),
                       ColorToken::TextPrimary, true, true);
        }
    }

    if (!IsEmpty(layout.destinationLabel)) {
        DrawString(L"Destination", FontRole::BodyStrong, TextAlign::Leading,
                   layout.destinationLabel, ColorToken::TextPrimary, true);
    }

    const D2D1_RECT_F field =
        !IsEmpty(layout.destinationField) ? layout.destinationField : layout.destinationBox;
    if (!IsEmpty(field)) {
        const bool enabled = model.destinationEnabled;
        const bool invalid = enabled && !model.destinationValid;
        const bool focused = enabled && IsFocused(UiHit::DestinationField, model);
        FillRoundRect(field, theme::kRadiusMd,
                      Brush(enabled ? ColorToken::Surface : ColorToken::SurfaceSunken));
        ColorToken border = ColorToken::BorderControl;
        float borderWidth = theme::kStrokeControl;
        if (!enabled) {
            border = ColorToken::BorderSubtle;
        } else if (invalid) {
            border = ColorToken::Danger;
            borderWidth = theme::kStrokeFocus;
        } else if (focused) {
            border = ColorToken::Accent;
            borderWidth = theme::kStrokeFocus;
        }
        StrokeRoundRect(field, theme::kRadiusMd, Brush(border), borderWidth);
        if (focused) {
            // t12/DR-8: focused+invalid must remain visibly focused while the danger frame stays
            // red. Draw the 2-DIP focusOuter outside the field and the 1-DIP focusInner just
            // inside it, so the field border (danger or accent) remains visible between them.
            StrokeRoundRect(Inset(field, -theme::kStrokeFocus),
                            theme::kRadiusMd + theme::kStrokeFocus,
                            Brush(ColorToken::FocusOuter), theme::kStrokeFocus);
            if (!m_highContrast) {
                // Keep the 1-DIP inner ring two DIPs inside the border so the 2-DIP danger
                // (or accent) frame remains fully visible between the two focus strokes.
                StrokeRoundRect(Inset(field, theme::kStrokeFocus),
                                theme::kRadiusMd - theme::kStrokeFocus,
                                Brush(ColorToken::FocusInner), theme::kStrokeFocusInner);
            }
        }
        // The native EDIT child window renders the value and caret on top of this frame.
    }

    DrawButton(layout.browseButton, L"Browse...", ButtonKind::Secondary,
               StateFor(UiHit::Browse, model.canBrowse, model),
               IsFocused(UiHit::Browse, model), model.canBrowse);
}

void Renderer::DrawList(const Layout& layout, const UiModel& model, const IRowSource& rows) {
    const D2D1_RECT_F frame = layout.listFrame;
    if (IsEmpty(frame)) {
        return;
    }

    if (!m_highContrast) {
        FillRoundRect(Rect(frame.left, frame.top + theme::kElevation1OffsetY, frame.right,
                           frame.bottom + theme::kElevation1OffsetY),
                      theme::kRadiusLg, Brush(ColorToken::Shadow));
    }
    FillRoundRect(frame, theme::kRadiusLg, Brush(ColorToken::Surface));
    StrokeRoundRect(frame, theme::kRadiusLg, Brush(ColorToken::BorderControl),
                    theme::kStrokeControl);

    const Columns columns = ResolveColumns(layout, frame);
    if (!IsEmpty(layout.listHeader)) {
        const D2D1_RECT_F header = layout.listHeader;
        FillRect(Rect(frame.left + theme::kStrokeControl,
                      header.bottom - theme::kStrokeDivider,
                      frame.right - theme::kStrokeControl, header.bottom),
                 Brush(ColorToken::BorderSubtle));
        const float textTop = header.top + theme::kListHeaderTextTop;
        const float textBottom = textTop + theme::kTextCaptionStrong.lineHeight;
        DrawString(L"Name", FontRole::CaptionStrong, TextAlign::Leading,
                   Rect(columns.name.left, textTop, columns.name.right, textBottom),
                   ColorToken::TextSecondary, true);
        DrawString(L"Size", FontRole::CaptionStrong, TextAlign::Trailing,
                   Rect(columns.size.left, textTop, columns.size.right, textBottom),
                   ColorToken::TextSecondary);
        DrawString(L"State", FontRole::CaptionStrong, TextAlign::Leading,
                   Rect(columns.state.left, textTop, columns.state.right, textBottom),
                   ColorToken::TextSecondary, true);
        DrawString(L"Progress", FontRole::CaptionStrong, TextAlign::Trailing,
                   Rect(columns.progress.left, textTop, columns.progress.right, textBottom),
                   ColorToken::TextSecondary);
    }

    const D2D1_RECT_F body = ListBodyOf(layout);
    if (IsEmpty(body)) {
        return;
    }

    int visibleRows = static_cast<int>(std::floor(Height(body) / layout.rowHeight));
    if (visibleRows < 1) {
        visibleRows = 1;
    }
    if (layout.visibleRows > 0) {
        visibleRows = std::min(visibleRows, std::max(1, layout.visibleRows));
    }

    // One clip guard for the whole list body; it pops when this function returns, even if a
    // draw call throws (UI-15).
    AxisClip bodyClip(m_renderTarget.Get(), body);

    if (model.rowCount == 0) {
        // Empty state (contract 3.8): header stays visible, content centered, no illustration.
        const std::wstring title = model.emptyTitle.empty() ? L"No items yet" : model.emptyTitle;
        const std::wstring message = model.emptyBody.empty()
                                         ? L"Add files or folders, then choose a destination."
                                         : model.emptyBody;
        D2D1_RECT_F titleRect = layout.emptyTitle;
        D2D1_RECT_F bodyRect = layout.emptyBody;
        if (IsEmpty(titleRect)) {
            const float centerX = (body.left + body.right) * 0.5f;
            const float halfWidth = theme::kEmptyStateMaxWidth * 0.5f;
            const float titleY =
                body.top + std::max(theme::kSpace5,
                                    (Height(body) - theme::kEmptyStateMinHeightForBody) * 0.5f);
            titleRect = Rect(centerX - halfWidth, titleY, centerX + halfWidth,
                             titleY + theme::kEmptyStateTitleHeight);
            bodyRect = Rect(centerX - halfWidth, titleY + theme::kSpace6, centerX + halfWidth,
                            titleY + theme::kSpace6 + theme::kEmptyStateBodyHeight);
        }
        // Contract 3.8: title always, body only at >=160 DIP, buttons only at >=96 DIP and
        // only when their rects actually fit the body (never a half-clipped button).
        const bool showBody = Height(body) >= theme::kEmptyStateMinHeightForBody;
        const bool allowButtons = Height(body) >= theme::kEmptyStateMinHeightForTitle;
        const auto fitsBody = [&body](const D2D1_RECT_F& rect) {
            return !IsEmpty(rect) && rect.top >= body.top && rect.bottom <= body.bottom;
        };
        DrawString(title, FontRole::Display, TextAlign::Center, titleRect,
                   ColorToken::TextPrimary, true);
        if (showBody) {
            DrawString(message, FontRole::BodyWrap, TextAlign::Center, bodyRect,
                       ColorToken::TextSecondary);
        }
        bool drewButton = false;
        if (allowButtons && fitsBody(layout.emptyAddFiles)) {
            DrawButton(layout.emptyAddFiles, L"Add Files", ButtonKind::Primary,
                       StateFor(UiHit::EmptyAddFiles, model.canAdd, model),
                       IsFocused(UiHit::EmptyAddFiles, model), model.canAdd);
            drewButton = true;
        }
        if (allowButtons && fitsBody(layout.emptyAddFolder)) {
            DrawButton(layout.emptyAddFolder, L"Add Folder", ButtonKind::Secondary,
                       StateFor(UiHit::EmptyAddFolder, model.canAdd, model),
                       IsFocused(UiHit::EmptyAddFolder, model), model.canAdd);
            drewButton = true;
        }
        if (showBody && !drewButton) {
            // Actionable hint when the layout does not provide the empty-state buttons yet.
            DrawString(L"Use Add Files, Add Folder, or drag items here.", FontRole::Caption,
                       TextAlign::Center,
                       Rect(bodyRect.left, bodyRect.bottom + theme::kSpace1, bodyRect.right,
                            bodyRect.bottom + theme::kSpace1 + theme::kTextCaption.lineHeight),
                       ColorToken::TextTertiary, true);
        }
    } else {
        const int firstVisible = std::max(0, model.scrollOffset);
        const int lastVisible =
            std::min(static_cast<int>(model.rowCount), firstVisible + visibleRows);
        for (int index = firstVisible; index < lastVisible; ++index) {
            RowView row;
            rows.GetRow(static_cast<size_t>(index), row);
            const D2D1_RECT_F rowRect = ListRowRect(layout, index - firstVisible);
            const bool selected = row.selected;
            if (selected) {
                FillRect(rowRect, Brush(ColorToken::Selection));
            } else if (index == model.hoveredRow) {
                FillRect(rowRect, Brush(ColorToken::SurfaceHover));
            }

            // Semantic state: a 3-DIP leading bar keeps text contrast independent of selection.
            ColorToken barToken = ColorToken::Transparent;
            ColorToken stateToken = ColorToken::TextSecondary;
            if (row.status == L"Failed") {
                barToken = ColorToken::Danger;
                stateToken = ColorToken::Danger;
            } else if (row.status == L"Done") {
                barToken = ColorToken::Success;
                stateToken = ColorToken::Success;
            } else if (row.status == L"Copying") {
                barToken = ColorToken::Accent;
                stateToken = ColorToken::Accent;
            } else if (row.status == L"Paused") {
                barToken = ColorToken::Warning;
                stateToken = ColorToken::Accent;
            } else if (row.status == L"Cancelled") {
                barToken = ColorToken::Warning;
                stateToken = ColorToken::Warning;
            }
            if (selected) {
                stateToken = ColorToken::SelectionText;
            }
            if (barToken != ColorToken::Transparent) {
                FillRect(Rect(rowRect.left, rowRect.top,
                              rowRect.left + theme::kStrokeSelectedBar, rowRect.bottom),
                         Brush(barToken));
            }

            const ColorToken nameToken =
                selected ? ColorToken::SelectionText
                         : (row.status == L"Failed" ? ColorToken::Danger
                                                    : ColorToken::TextPrimary);
            const ColorToken metaToken =
                selected ? ColorToken::SelectionText : ColorToken::TextSecondary;

            // Code-drawn 12-DIP glyphs (no image/font asset): folder for directories, page
            // for files. Name text starts after the glyph, matching contract 3.8's +24 offset.
            const D2D1_RECT_F glyphRect =
                Rect(columns.name.left,
                     rowRect.top + (Height(rowRect) - theme::kGlyphSize) * 0.5f,
                     columns.name.left + theme::kGlyphSize,
                     rowRect.top + (Height(rowRect) + theme::kGlyphSize) * 0.5f);
            const ColorToken glyphToken =
                selected ? ColorToken::SelectionText : ColorToken::TextTertiary;
            if (row.isDirectory) {
                DrawFolderGlyph(glyphRect, glyphToken);
            } else {
                DrawFileGlyph(glyphRect, glyphToken);
            }

            DrawString(row.name, FontRole::Body, TextAlign::Leading,
                       Rect(columns.name.left + theme::kGlyphSize, rowRect.top,
                            columns.name.right, rowRect.bottom),
                       nameToken, true);
            DrawString(row.sizeText.empty() ? std::wstring(L"\u2014") : row.sizeText,
                       FontRole::Caption, TextAlign::Trailing,
                       Rect(columns.size.left, rowRect.top, columns.size.right, rowRect.bottom),
                       metaToken, false, true);
            DrawString(row.status, FontRole::CaptionStrong, TextAlign::Leading,
                       Rect(columns.state.left, rowRect.top, columns.state.right, rowRect.bottom),
                       stateToken, true);

            const float cellWidth = Width(columns.progress);
            if (row.progress >= 0.0f && cellWidth > theme::kProgressCellReserve) {
                const float trackWidth = cellWidth - theme::kProgressCellReserve;
                const D2D1_RECT_F track =
                    Rect(columns.progress.left,
                         rowRect.top + (Height(rowRect) - theme::kProgressCellHeight) * 0.5f,
                         columns.progress.left + trackWidth,
                         rowRect.top + (Height(rowRect) + theme::kProgressCellHeight) * 0.5f);
                DrawProgressBar(track, row.progress, ColorToken::ProgressFill);
                const std::wstring percent =
                    row.progressText.empty() ? PercentText(row.progress) : row.progressText;
                DrawString(percent, FontRole::CaptionStrong, TextAlign::Trailing,
                           Rect(track.right + theme::kSpace2, rowRect.top,
                                columns.progress.right, rowRect.bottom),
                           selected ? ColorToken::SelectionText : ColorToken::TextSecondary,
                           false, true);
            } else {
                DrawString(L"\u2014", FontRole::Caption, TextAlign::Trailing,
                           Rect(columns.progress.left, rowRect.top, columns.progress.right,
                                rowRect.bottom),
                           metaToken);
            }

            if (model.focusVisible && model.focused == UiHit::List &&
                model.focusedRow == index) {
                DrawFocusRingInside(rowRect);
            }
        }
    }


    // Scrollbar (visual only; the wheel and keyboard handle scrolling).
    const int totalRows = static_cast<int>(model.rowCount);
    if (totalRows > visibleRows && visibleRows > 0) {
        const float trackLeft = frame.right - theme::kScrollbarInset;
        const D2D1_RECT_F track =
            Rect(trackLeft, body.top + theme::kSpace1, trackLeft + theme::kScrollbarWidth,
                 body.bottom - theme::kSpace1);
        if (!IsEmpty(track)) {
            const float radius = theme::kScrollbarWidth * 0.5f;
            FillRoundRect(track, radius, Brush(ColorToken::BorderSubtle));
            const float thumbHeight =
                std::max(theme::kSpace5,
                         Height(track) * static_cast<float>(visibleRows) /
                             static_cast<float>(totalRows));
            const float maxScroll = static_cast<float>(totalRows - visibleRows);
            const float fraction =
                maxScroll > 0.0f
                    ? static_cast<float>(std::max(0, model.scrollOffset)) / maxScroll
                    : 0.0f;
            const float thumbTop =
                track.top + (Height(track) - thumbHeight) * Clamp01(fraction);
            FillRoundRect(Rect(track.left, thumbTop, track.right, thumbTop + thumbHeight),
                          radius, Brush(ColorToken::TextTertiary));
        }
    }
}

void Renderer::DrawOptionsRail(const Layout& layout, const UiModel& model) {
    if (IsEmpty(layout.optionsRail)) {
        return;
    }
    const bool enabled = model.advancedEnabled;
    const float railOffset = std::max(0.0f, layout.railScrollOffset);
    {
        // Clip to the rail viewport and translate by the compact-mode scroll offset so cards
        // can never paint over the status strip (contract 3.9).
        AxisClip railClip(m_renderTarget.Get(), layout.optionsRail);
        TransformScope railScroll(m_renderTarget.Get(),
                                  D2D1::Matrix3x2F::Translation(0.0f, -railOffset));

    // Transfer card.
    if (!IsEmpty(layout.railTransfer)) {
        DrawCard(layout.railTransfer, L"Transfer");
        if (!IsEmpty(layout.railMode)) {
            const wchar_t* modes[] = { L"Copy", L"Move" };
            const int selected = model.modeIndex == 1 ? 1 : 0;
            DrawSegmented(layout.railMode, modes, 2, selected, enabled,
                          IsFocused(UiHit::RailModeCopy, model) ||
                              IsFocused(UiHit::RailModeMove, model),
                          ModeIndexFromHit(model.hovered), ModeIndexFromHit(model.pressed),
                          false);
        }
        DrawString(L"If exists", FontRole::Caption, TextAlign::Leading,
                   Rect(layout.railTransfer.left + theme::kCardPadding,
                        layout.railTransfer.top + theme::kRailPolicyCaptionTop,
                        layout.railTransfer.right - theme::kCardPadding,
                        layout.railTransfer.top + theme::kRailPolicyCaptionTop +
                            theme::kTextCaption.lineHeight),
                   ColorToken::TextSecondary, true);
        if (!IsEmpty(layout.railPolicy)) {
            const wchar_t* policies[] = { L"Overwrite", L"Skip", L"Rename" };
            const int selected = std::clamp(model.policyIndex, 0, 2);
            DrawSegmented(layout.railPolicy, policies, 3, selected, enabled,
                          IsFocused(UiHit::RailPolicyOverwrite, model) ||
                              IsFocused(UiHit::RailPolicySkip, model) ||
                              IsFocused(UiHit::RailPolicyRename, model),
                          PolicyIndexFromHit(model.hovered),
                          PolicyIndexFromHit(model.pressed), true);
        }
    }

    // Copy options card.
    if (!IsEmpty(layout.railOptions)) {
        DrawCard(layout.railOptions, L"Copy options");
        DrawCheckbox(layout.railVerify, L"Verify", model.hasVerify, enabled,
                     IsFocused(UiHit::RailVerify, model),
                     StateFor(UiHit::RailVerify, enabled, model));
        DrawCheckbox(layout.railTimestamps, L"Timestamps", model.hasTimestamps, enabled,
                     IsFocused(UiHit::RailTimestamps, model),
                     StateFor(UiHit::RailTimestamps, enabled, model));
        DrawCheckbox(layout.railAttributes, L"Attributes", model.hasAttributes, enabled,
                     IsFocused(UiHit::RailAttributes, model),
                     StateFor(UiHit::RailAttributes, enabled, model));
        DrawCheckbox(layout.railAcl, L"ACL", model.hasAcl, enabled,
                     IsFocused(UiHit::RailAcl, model),
                     StateFor(UiHit::RailAcl, enabled, model));
    }

    // Performance card.
    if (!IsEmpty(layout.railPerformance)) {
        DrawCard(layout.railPerformance, L"Performance");
        D2D1_RECT_F minus = layout.railWorkersMinus;
        D2D1_RECT_F value = layout.railWorkersValue;
        D2D1_RECT_F plus = layout.railWorkersPlus;
        if (IsEmpty(minus) && !IsEmpty(layout.railWorkers)) {
            minus = Rect(layout.railWorkers.left, layout.railWorkers.top,
                         layout.railWorkers.left + theme::kStepperButtonWidth,
                         layout.railWorkers.top + theme::kStepperButtonWidth);
            value = Rect(minus.right, minus.top, minus.right + theme::kStepperValueWidth,
                         minus.bottom);
            plus = Rect(value.right, value.top, value.right + theme::kStepperButtonWidth,
                        value.bottom);
        }
        if (!IsEmpty(minus) && !IsEmpty(value) && !IsEmpty(plus)) {
            DrawStepper(minus, value, plus, model);
            if (!IsEmpty(layout.railWorkers) &&
                Width(layout.railWorkers) >= theme::kStepperWidth) {
                DrawString(L"0 = Auto", FontRole::Caption, TextAlign::Leading,
                           Rect(plus.right + theme::kSpace2, plus.top + theme::kSpace2,
                                layout.railPerformance.right - theme::kCardPadding,
                                plus.top + theme::kSpace2 + theme::kTextCaption.lineHeight),
                           ColorToken::TextSecondary, true);
            }
        }
    }
    } // rail clip/scroll scope

    // Compact-mode rail scrollbar (contract 3.9). Content height is the lowest card bottom.
    float contentBottom = layout.optionsRail.top;
    contentBottom = std::max(contentBottom, layout.railTransfer.bottom);
    contentBottom = std::max(contentBottom, layout.railOptions.bottom);
    contentBottom = std::max(contentBottom, layout.railPerformance.bottom);
    const float contentHeight = contentBottom - layout.optionsRail.top;
    const float viewportHeight = Height(layout.optionsRail);
    if (contentHeight > viewportHeight + 1.0f) {
        const float trackLeft = layout.optionsRail.right - theme::kScrollbarInset;
        const D2D1_RECT_F track =
            Rect(trackLeft, layout.optionsRail.top + theme::kSpace1,
                 trackLeft + theme::kScrollbarWidth,
                 layout.optionsRail.bottom - theme::kSpace1);
        if (!IsEmpty(track)) {
            const float radius = theme::kScrollbarWidth * 0.5f;
            FillRoundRect(track, radius, Brush(ColorToken::BorderSubtle));
            const float thumbHeight =
                std::max(theme::kSpace5, Height(track) * viewportHeight / contentHeight);
            const float maxScroll = contentHeight - viewportHeight;
            const float fraction =
                maxScroll > 0.0f ? theme::Clamp01(railOffset / maxScroll) : 0.0f;
            const float thumbTop =
                track.top + (Height(track) - thumbHeight) * fraction;
            FillRoundRect(Rect(track.left, thumbTop, track.right, thumbTop + thumbHeight),
                          radius, Brush(ColorToken::TextTertiary));
        }
    }
}

void Renderer::DrawLegacyAdvanced(const Layout& layout, const UiModel& model) {
    // Compatibility path only: the pre-t4 layout still exposes the Advanced panel. The new
    // layout replaces it with the options rail, so nothing here is drawn once optionsRail exists.
    if (!IsEmpty(layout.optionsRail)) {
        return;
    }
    if (IsEmpty(layout.advancedPanel) && IsEmpty(layout.advancedToggle)) {
        return;
    }
    const bool enabled = model.advancedEnabled;

    if (!IsEmpty(layout.advancedToggle)) {
        const ColorToken toggleToken = IsFocused(UiHit::AdvancedToggle, model)
                                           ? ColorToken::TextPrimary
                                           : ColorToken::TextSecondary;
        DrawString(model.advancedOpen ? L"\u25BE Advanced" : L"\u25B8 Advanced",
                   FontRole::BodyStrong, TextAlign::Leading, layout.advancedToggle,
                   toggleToken, true);
    }
    if (!model.advancedOpen || IsEmpty(layout.advancedPanel)) {
        return;
    }

    DrawCard(layout.advancedPanel, nullptr);
    DrawCheckbox(layout.advancedVerify, L"Verify after copy", model.hasVerify, enabled,
                 IsFocused(UiHit::AdvancedVerify, model),
                 StateFor(UiHit::AdvancedVerify, enabled, model));
    DrawCheckbox(layout.advancedTimestamps, L"Preserve timestamps", model.hasTimestamps, enabled,
                 IsFocused(UiHit::AdvancedTimestamps, model),
                 StateFor(UiHit::AdvancedTimestamps, enabled, model));
    DrawCheckbox(layout.advancedAttributes, L"Preserve attributes", model.hasAttributes, enabled,
                 IsFocused(UiHit::AdvancedAttributes, model),
                 StateFor(UiHit::AdvancedAttributes, enabled, model));
    DrawCheckbox(layout.advancedAcl, L"Preserve ACL/owner", model.hasAcl, enabled,
                 IsFocused(UiHit::AdvancedAcl, model),
                 StateFor(UiHit::AdvancedAcl, enabled, model));

    if (!IsEmpty(layout.advancedPolicy)) {
        const wchar_t* labels[] = { L"Overwrite", L"Skip", L"Rename" };
        DrawString(L"Same name:", FontRole::Caption, TextAlign::Trailing,
                   Rect(layout.advancedPolicy.left - theme::kLegacyLabelColumnWidth,
                        layout.advancedPolicy.top,
                        layout.advancedPolicy.left - theme::kLegacyLabelGap,
                        layout.advancedPolicy.bottom),
                   ColorToken::TextSecondary, true);
        DrawButton(layout.advancedPolicy, labels[std::clamp(model.policyIndex, 0, 2)],
                   ButtonKind::Secondary,
                   StateFor(UiHit::AdvancedPolicy, enabled, model),
                   IsFocused(UiHit::AdvancedPolicy, model), enabled);
    }

    if (!IsEmpty(layout.advancedWorkersMinus) && !IsEmpty(layout.advancedWorkersPlus)) {
        const int workers = std::clamp(model.workers, 0, static_cast<int>(theme::kStepperMax));
        const bool canDecrease = enabled && workers > 0;
        const bool canIncrease = enabled && workers < static_cast<int>(theme::kStepperMax);
        DrawString(L"Workers:", FontRole::Caption, TextAlign::Trailing,
                   Rect(layout.advancedWorkersMinus.left - theme::kLegacyLabelColumnWidth,
                        layout.advancedWorkersMinus.top,
                        layout.advancedWorkersMinus.left - theme::kLegacyLabelGap,
                        layout.advancedWorkersMinus.bottom),
                   ColorToken::TextSecondary, true);
        DrawButton(layout.advancedWorkersMinus, L"", ButtonKind::Secondary,
                   StateFor(UiHit::AdvancedWorkersMinus, canDecrease, model),
                   IsFocused(UiHit::AdvancedWorkersMinus, model), canDecrease);
        DrawStepperGlyph(layout.advancedWorkersMinus, false,
                         canDecrease ? ColorToken::TextPrimary : ColorToken::TextDisabled);
        DrawButton(layout.advancedWorkersPlus, L"", ButtonKind::Secondary,
                   StateFor(UiHit::AdvancedWorkersPlus, canIncrease, model),
                   IsFocused(UiHit::AdvancedWorkersPlus, model), canIncrease);
        DrawStepperGlyph(layout.advancedWorkersPlus, true,
                         canIncrease ? ColorToken::TextPrimary : ColorToken::TextDisabled);
        const std::wstring valueText =
            workers == 0 ? std::wstring(L"Auto") : std::to_wstring(workers);
        DrawString(valueText, FontRole::BodyStrong, TextAlign::Center,
                   Rect(layout.advancedWorkersMinus.right + theme::kSpace1,
                        layout.advancedWorkersMinus.top,
                        layout.advancedWorkersPlus.left - theme::kSpace1,
                        layout.advancedWorkersMinus.bottom),
                   enabled ? ColorToken::TextPrimary : ColorToken::TextDisabled, false, true);
    }
}

void Renderer::DrawStatusStrip(const Layout& layout, const UiModel& model) {
    const D2D1_RECT_F strip =
        !IsEmpty(layout.actionStrip) ? layout.actionStrip : layout.statusStrip;
    if (IsEmpty(strip)) {
        return;
    }
    FillRect(strip, Brush(ColorToken::Surface));
    FillRect(Rect(strip.left, strip.top, strip.right, strip.top + theme::kStrokeDivider),
             Brush(ColorToken::BorderSubtle));

    if (!IsEmpty(layout.progressTrack)) {
        ColorToken fill = ColorToken::ProgressFill;
        if (model.failed) {
            fill = ColorToken::Danger;
        } else if (model.cancelled) {
            fill = ColorToken::Warning;
        } else if (model.paused) {
            fill = ColorToken::ProgressPaused;
        }
        DrawProgressBar(layout.progressTrack, model.progress01, fill);
    }

    if (!IsEmpty(layout.progressPercent)) {
        const bool showPercent = model.running || model.failed || model.cancelled ||
                                 model.progress01 > 0.0f;
        if (showPercent) {
            DrawString(PercentText(model.progress01), FontRole::CaptionStrong,
                       TextAlign::Trailing, layout.progressPercent, ColorToken::TextPrimary,
                       false, true);
        }
    }

    // State + detail: the new layout provides the rects; the legacy strip derives them.
    D2D1_RECT_F stateRect = layout.stateText;
    D2D1_RECT_F detailRect = layout.detailText;
    if (IsEmpty(stateRect)) {
        const float trackLeft =
            !IsEmpty(layout.progressTrack) ? layout.progressTrack.left
                                           : strip.left + theme::kSpace3;
        float limit = strip.right - theme::kSpace3;
        const D2D1_RECT_F actionRects[] = { layout.pauseButton, layout.resumeButton,
                                            layout.cancelButton };
        for (const D2D1_RECT_F& action : actionRects) {
            if (!IsEmpty(action) && action.left > trackLeft) {
                limit = std::min(limit, action.left - theme::kSpace3);
            }
        }
        const float stateTop = !IsEmpty(layout.progressTrack)
                                   ? layout.progressTrack.bottom + theme::kSpace1
                                   : strip.top + theme::kSpace2;
        stateRect = Rect(trackLeft, stateTop, limit,
                         stateTop + theme::kLegacyStateHeight);
        detailRect = Rect(trackLeft, stateRect.bottom + theme::kLegacyDetailGap, limit,
                          stateRect.bottom + theme::kLegacyDetailGap +
                              theme::kTextCaption.lineHeight);
    }

    if (!model.stateText.empty()) {
        DrawString(model.stateText, FontRole::BodyStrong, TextAlign::Leading, stateRect,
                   ColorToken::TextPrimary, true);
    }
    const std::wstring detail = DetailText(model);
    if (!detail.empty()) {
        DrawString(detail, FontRole::Caption, TextAlign::Leading, detailRect,
                   ColorToken::TextSecondary, true, true);
    }

    const bool newActions = !IsEmpty(layout.actionCopy) || !IsEmpty(layout.actionMove) ||
                            !IsEmpty(layout.actionPause) || !IsEmpty(layout.actionResume) ||
                            !IsEmpty(layout.actionCancel);
    if (newActions) {
        if (model.running) {
            if (model.paused) {
                DrawButton(layout.actionResume, L"Resume", ButtonKind::Primary,
                           StateFor(UiHit::Resume, model.canResume, model),
                           IsFocused(UiHit::Resume, model), model.canResume);
            } else {
                DrawButton(layout.actionPause, L"Pause", ButtonKind::Primary,
                           StateFor(UiHit::Pause, model.canPause, model),
                           IsFocused(UiHit::Pause, model), model.canPause);
            }
            // Cancel stays secondary with danger text so a stray Enter cannot cancel a copy.
            DrawButton(layout.actionCancel, L"Cancel", ButtonKind::Secondary,
                       StateFor(UiHit::Cancel, model.canCancel, model),
                       IsFocused(UiHit::Cancel, model), model.canCancel, true);
        } else {
            DrawButton(layout.actionCopy, L"Copy", ButtonKind::Primary,
                       StateFor(UiHit::Copy, model.canStart, model),
                       IsFocused(UiHit::Copy, model), model.canStart);
            DrawButton(layout.actionMove, L"Move", ButtonKind::Secondary,
                       StateFor(UiHit::Move, model.canStart, model),
                       IsFocused(UiHit::Move, model), model.canStart);
        }
    } else {
        // Legacy layout: all five action rects exist and stay hit-testable, so all are drawn.
        DrawButton(layout.copyButton, L"Copy", ButtonKind::Primary,
                   StateFor(UiHit::Copy, model.canStart, model),
                   IsFocused(UiHit::Copy, model), model.canStart);
        DrawButton(layout.moveButton, L"Move", ButtonKind::Secondary,
                   StateFor(UiHit::Move, model.canStart, model),
                   IsFocused(UiHit::Move, model), model.canStart);
        DrawButton(layout.pauseButton, L"Pause", ButtonKind::Primary,
                   StateFor(UiHit::Pause, model.canPause, model),
                   IsFocused(UiHit::Pause, model), model.canPause);
        DrawButton(layout.resumeButton, L"Resume", ButtonKind::Primary,
                   StateFor(UiHit::Resume, model.canResume, model),
                   IsFocused(UiHit::Resume, model), model.canResume);
        DrawButton(layout.cancelButton, L"Cancel", ButtonKind::Secondary,
                   StateFor(UiHit::Cancel, model.canCancel, model),
                   IsFocused(UiHit::Cancel, model), model.canCancel, true);
        if (!IsEmpty(layout.moveButton) && !IsEmpty(layout.statusStrip)) {
            DrawString(L"Ctrl/Shift click to multi-select.  Drag files or folders onto the window.",
                       FontRole::Caption, TextAlign::Leading,
                       Rect(layout.moveButton.right + theme::kSpace4, layout.copyButton.top,
                            layout.statusStrip.right - theme::kSpace3, layout.copyButton.bottom),
                       ColorToken::TextSecondary, true);
        }
    }
}

void Renderer::FillRect(const D2D1_RECT_F& rect, ID2D1Brush* brush) {
    if (brush != nullptr && !IsEmpty(rect)) {
        m_renderTarget->FillRectangle(rect, brush);
    }
}

void Renderer::FillRoundRect(const D2D1_RECT_F& rect, float radius, ID2D1Brush* brush) {
    if (brush != nullptr && !IsEmpty(rect)) {
        const float clamped =
            std::min(radius, std::min(Width(rect), Height(rect)) * 0.5f);
        m_renderTarget->FillRoundedRectangle(D2D1::RoundedRect(rect, clamped, clamped), brush);
    }
}

void Renderer::StrokeRect(const D2D1_RECT_F& rect, ID2D1Brush* brush, float width) {
    if (brush != nullptr && !IsEmpty(rect)) {
        m_renderTarget->DrawRectangle(rect, brush, width);
    }
}

void Renderer::StrokeRoundRect(const D2D1_RECT_F& rect, float radius, ID2D1Brush* brush,
                               float width) {
    if (brush != nullptr && !IsEmpty(rect)) {
        const float clamped =
            std::min(radius, std::min(Width(rect), Height(rect)) * 0.5f);
        m_renderTarget->DrawRoundedRectangle(D2D1::RoundedRect(rect, clamped, clamped), brush,
                                             width);
    }
}

void Renderer::DrawCard(const D2D1_RECT_F& rect, const wchar_t* title) {
    if (IsEmpty(rect)) {
        return;
    }
    if (!m_highContrast) {
        FillRoundRect(Rect(rect.left, rect.top + theme::kElevation1OffsetY, rect.right,
                           rect.bottom + theme::kElevation1OffsetY),
                      theme::kRadiusLg, Brush(ColorToken::Shadow));
    }
    FillRoundRect(rect, theme::kRadiusLg, Brush(ColorToken::Surface));
    StrokeRoundRect(rect, theme::kRadiusLg, Brush(ColorToken::BorderSubtle),
                    theme::kStrokeControl);
    if (title != nullptr) {
        DrawString(title, FontRole::CaptionStrong, TextAlign::Leading,
                   Rect(rect.left + theme::kCardPadding, rect.top + theme::kCardPadding,
                        rect.right - theme::kCardPadding,
                        rect.top + theme::kCardPadding + theme::kTextCaptionStrong.lineHeight),
                   ColorToken::TextSecondary, true);
    }
}

bool Renderer::MeasureTextWidth(const std::wstring& text, bool caption, float& widthDip) const {
    widthDip = 0.0f;
    if (!m_writeFactory || text.empty()) {
        return false;
    }
    IDWriteTextFormat* format =
        Format(caption ? FontRole::Caption : FontRole::Body, TextAlign::Leading);
    if (format == nullptr) {
        return false;
    }
    ComPtr<IDWriteTextLayout> layout;
    const HRESULT hr = m_writeFactory->CreateTextLayout(
        text.c_str(), static_cast<UINT32>(text.size()), format, 100000.0f, 1000.0f,
        layout.GetAddressOf());
    if (FAILED(hr) || !layout) {
        return false;
    }
    if (m_tabularFigures) {
        const DWRITE_TEXT_RANGE range{ 0, static_cast<UINT32>(text.size()) };
        layout->SetTypography(m_tabularFigures.Get(), range);
    }
    DWRITE_TEXT_METRICS metrics{};
    if (FAILED(layout->GetMetrics(&metrics))) {
        return false;
    }
    widthDip = metrics.widthIncludingTrailingWhitespace;
    return true;
}

void Renderer::DrawString(const std::wstring& text, FontRole role, TextAlign align,
                          const D2D1_RECT_F& rect, theme::ColorToken token, bool ellipsis,
                          bool tabular) {
    if (text.empty() || IsEmpty(rect)) {
        return;
    }
    IDWriteTextFormat* format = Format(role, align);
    ID2D1Brush* brush = Brush(token);
    if (format == nullptr || brush == nullptr) {
        return;
    }

    if (!ellipsis && !tabular) {
        m_renderTarget->DrawTextW(text.c_str(), static_cast<UINT32>(text.size()), format, rect,
                                  brush, D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                  DWRITE_MEASURING_MODE_NATURAL);
        return;
    }

    // Ellipsis and tabular figures need a text layout. This is the same allocation class the
    // previous DrawTextW path made internally; the typography and trimming-sign objects are
    // created once (device-independent) and reused.
    ComPtr<IDWriteTextLayout> layout;
    if (FAILED(m_writeFactory->CreateTextLayout(text.c_str(), static_cast<UINT32>(text.size()),
                                                 format, Width(rect), Height(rect),
                                                 layout.GetAddressOf())) ||
        !layout) {
        m_renderTarget->DrawTextW(text.c_str(), static_cast<UINT32>(text.size()), format, rect,
                                  brush, D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                  DWRITE_MEASURING_MODE_NATURAL);
        return;
    }
    if (ellipsis) {
        IDWriteInlineObject* sign = TrimmingSign(role);
        if (sign != nullptr) {
            const DWRITE_TRIMMING trimming{ DWRITE_TRIMMING_GRANULARITY_CHARACTER, 0, 0 };
            layout->SetTrimming(&trimming, sign);
        }
    }
    if (tabular && m_tabularFigures) {
        layout->SetTypography(m_tabularFigures.Get(),
                              DWRITE_TEXT_RANGE{ 0, static_cast<UINT32>(text.size()) });
    }
    m_renderTarget->DrawTextLayout(D2D1::Point2F(rect.left, rect.top), layout.Get(), brush,
                                   D2D1_DRAW_TEXT_OPTIONS_CLIP);
}

void Renderer::DrawFocusRing(const D2D1_RECT_F& rect, float radius) {
    if (IsEmpty(rect)) {
        return;
    }
    // 2-DIP focusOuter outside the control plus a 1-DIP focusInner inside the outer ring
    // (contract 3). High contrast uses a single 2-DIP highlight ring (contract 5.4).
    StrokeRoundRect(Inset(rect, -theme::kStrokeControl), radius + theme::kStrokeControl,
                    Brush(ColorToken::FocusOuter), theme::kStrokeFocus);
    if (!m_highContrast) {
        StrokeRoundRect(rect, radius, Brush(ColorToken::FocusInner),
                        theme::kStrokeFocusInner);
    }
}

void Renderer::DrawFocusRingInside(const D2D1_RECT_F& rect) {
    if (IsEmpty(rect)) {
        return;
    }
    // Rows draw the ring inside their own edges so it cannot overlap a neighbour.
    StrokeRoundRect(Inset(rect, theme::kStrokeControl), theme::kRadiusSm,
                    Brush(ColorToken::FocusOuter), theme::kStrokeFocus);
    if (!m_highContrast) {
        StrokeRoundRect(Inset(rect, theme::kStrokeControl + theme::kStrokeFocus),
                        theme::kRadiusSm, Brush(ColorToken::FocusInner),
                        theme::kStrokeFocusInner);
    }
}

void Renderer::DrawButton(const D2D1_RECT_F& rect, const std::wstring& label, ButtonKind kind,
                          UiState state, bool focused, bool enabled, bool dangerText) {
    if (IsEmpty(rect)) {
        return;
    }
    if (!enabled) {
        state = UiState::Disabled;
    }
    const ButtonVisual visual = VisualFor(kind, state);
    if (visual.fill != ColorToken::Transparent) {
        FillRoundRect(rect, theme::kRadiusMd, Brush(visual.fill));
    }
    if (visual.border != ColorToken::Transparent) {
        StrokeRoundRect(rect, theme::kRadiusMd, Brush(visual.border), theme::kStrokeControl);
    }
    ColorToken textToken = visual.text;
    if (dangerText && enabled) {
        textToken = ColorToken::Danger;
    }
    if (!label.empty()) {
        // t9/T4-R2: compact command-row buttons keep the exact 02 section 4.5 rects (Remove 80,
        // Clear 64 DIP) but still carry 14/600 labels. The standard 16-DIP inset would ellipsize
        // them, so narrow buttons use the 8-DIP token inset; wider buttons keep 16 DIP.
        const float inset = Width(rect) < 96.0f ? theme::kSpace2 : theme::kButtonPadding;
        DrawString(label, FontRole::BodyStrong, TextAlign::Center,
                   Rect(rect.left + inset, rect.top, rect.right - inset, rect.bottom),
                   textToken, true);
    }
    if (focused && enabled) {
        DrawFocusRing(rect, theme::kRadiusMd);
    }
}

void Renderer::DrawCheckbox(const D2D1_RECT_F& rect, const std::wstring& label, bool checked,
                            bool enabled, bool focused, UiState state) {
    if (IsEmpty(rect)) {
        return;
    }
    const float boxTop = rect.top + (Height(rect) - theme::kCheckboxSize) * 0.5f;
    const D2D1_RECT_F box =
        Rect(rect.left, boxTop, rect.left + theme::kCheckboxSize,
             boxTop + theme::kCheckboxSize);

    ColorToken fill = ColorToken::Surface;
    ColorToken border = ColorToken::BorderControl;
    ColorToken glyph = ColorToken::TextOnAccent;
    ColorToken labelToken = ColorToken::TextPrimary;
    if (!enabled) {
        fill = ColorToken::SurfaceSunken;
        border = ColorToken::BorderSubtle;
        glyph = ColorToken::TextDisabled;
        labelToken = ColorToken::TextDisabled;
    } else if (state == UiState::Pressed) {
        fill = ColorToken::AccentPressed;
        border = ColorToken::AccentPressed;
    } else if (checked) {
        fill = state == UiState::Hover ? ColorToken::AccentHover : ColorToken::Accent;
        border = fill;
    } else if (state == UiState::Hover) {
        border = ColorToken::Accent;
    }

    FillRoundRect(box, theme::kRadiusSm, Brush(fill));
    StrokeRoundRect(box, theme::kRadiusSm, Brush(border), theme::kStrokeControl);
    if (checked) {
        DrawCheckGlyph(box, glyph);
    }
    DrawString(label, FontRole::Body, TextAlign::Leading,
               Rect(box.right + theme::kCheckboxLabelGap, rect.top, rect.right, rect.bottom),
               labelToken, true);
    if (focused && enabled) {
        DrawFocusRing(box, theme::kRadiusSm);
    }
}

void Renderer::DrawSegmented(const D2D1_RECT_F& rect, const wchar_t* const* labels, int count,
                             int selected, bool enabled, bool focused, int hoveredIndex,
                             int pressedIndex, bool compactText) {
    if (IsEmpty(rect) || labels == nullptr || count <= 0) {
        return;
    }
    FillRoundRect(rect, theme::kRadiusMd, Brush(ColorToken::SurfaceSunken));
    StrokeRoundRect(rect, theme::kRadiusMd, Brush(ColorToken::BorderSubtle),
                    theme::kStrokeControl);

    const D2D1_RECT_F inner = Inset(rect, theme::kSegmentInset);
    const float gap = theme::kSegmentGap;
    const float segmentWidth =
        (Width(inner) - gap * static_cast<float>(count - 1)) / static_cast<float>(count);
    if (segmentWidth <= 0.0f) {
        return;
    }

    for (int index = 0; index < count; ++index) {
        const float left = inner.left + static_cast<float>(index) * (segmentWidth + gap);
        const D2D1_RECT_F segment = Rect(left, inner.top, left + segmentWidth, inner.bottom);
        if (index == selected) {
            FillRoundRect(segment, theme::kRadiusSm,
                          Brush(enabled ? ColorToken::Surface : ColorToken::SurfaceSunken));
            StrokeRoundRect(segment, theme::kRadiusSm,
                            Brush(enabled ? ColorToken::BorderControl
                                          : ColorToken::BorderSubtle),
                            theme::kStrokeControl);
        } else if (enabled && index == pressedIndex) {
            FillRoundRect(segment, theme::kRadiusSm, Brush(ColorToken::AccentSubtle));
        }

        ColorToken textToken = ColorToken::TextSecondary;
        if (!enabled) {
            textToken = ColorToken::TextDisabled;
        } else if (index == selected || index == hoveredIndex || index == pressedIndex) {
            textToken = ColorToken::TextPrimary;
        }
        const FontRole role =
            compactText ? (index == selected ? FontRole::CaptionStrong : FontRole::Caption)
                        : (index == selected ? FontRole::BodyStrong : FontRole::Body);
        DrawString(labels[index], role, TextAlign::Center, segment, textToken, true);
    }

    if (focused && enabled) {
        DrawFocusRing(rect, theme::kRadiusMd);
    }
}

void Renderer::DrawStepper(const D2D1_RECT_F& minus, const D2D1_RECT_F& value,
                           const D2D1_RECT_F& plus, const UiModel& model) {
    const bool enabled = model.advancedEnabled;
    const int workers = std::clamp(model.workers, 0, static_cast<int>(theme::kStepperMax));
    const bool canDecrease = enabled && workers > 0;
    const bool canIncrease = enabled && workers < static_cast<int>(theme::kStepperMax);

    DrawButton(minus, L"", ButtonKind::Secondary,
               StateFor(UiHit::RailWorkersMinus, canDecrease, model),
               IsFocused(UiHit::RailWorkersMinus, model), canDecrease);
    DrawStepperGlyph(minus, false,
                     canDecrease ? ColorToken::TextPrimary : ColorToken::TextDisabled);

    DrawButton(plus, L"", ButtonKind::Secondary,
               StateFor(UiHit::RailWorkersPlus, canIncrease, model),
               IsFocused(UiHit::RailWorkersPlus, model), canIncrease);
    DrawStepperGlyph(plus, true,
                     canIncrease ? ColorToken::TextPrimary : ColorToken::TextDisabled);

    if (!IsEmpty(value)) {
        FillRoundRect(value, theme::kRadiusMd, Brush(ColorToken::Surface));
        StrokeRoundRect(value, theme::kRadiusMd, Brush(ColorToken::BorderControl),
                        theme::kStrokeControl);
        const std::wstring text =
            workers == 0 ? std::wstring(L"Auto") : std::to_wstring(workers);
        DrawString(text, FontRole::BodyStrong, TextAlign::Center, value,
                   enabled ? ColorToken::TextPrimary : ColorToken::TextDisabled, false, true);
    }
}

void Renderer::DrawStepperGlyph(const D2D1_RECT_F& button, bool plus,
                                theme::ColorToken token) {
    if (IsEmpty(button)) {
        return;
    }
    ID2D1Brush* brush = Brush(token);
    if (brush == nullptr) {
        return;
    }
    const float centerX = (button.left + button.right) * 0.5f;
    const float centerY = (button.top + button.bottom) * 0.5f;
    const float half = theme::kGlyphSize * 0.5f;
    ID2D1StrokeStyle* style = m_roundStroke.Get();
    m_renderTarget->DrawLine(D2D1::Point2F(centerX - half, centerY),
                             D2D1::Point2F(centerX + half, centerY), brush,
                             theme::kStrokeGlyph, style);
    if (plus) {
        m_renderTarget->DrawLine(D2D1::Point2F(centerX, centerY - half),
                                 D2D1::Point2F(centerX, centerY + half), brush,
                                 theme::kStrokeGlyph, style);
    }
}

void Renderer::DrawProgressBar(const D2D1_RECT_F& rect, float fraction,
                               theme::ColorToken fill) {
    if (IsEmpty(rect)) {
        return;
    }
    const float radius = std::min(theme::kRadiusSm, Height(rect) * 0.5f);
    FillRoundRect(rect, radius, Brush(ColorToken::ProgressTrack));
    const float clamped = Clamp01(fraction);
    if (clamped <= 0.0f) {
        return;
    }
    const D2D1_RECT_F fillRect =
        Rect(rect.left, rect.top, rect.left + Width(rect) * clamped, rect.bottom);
    const float fillRadius = std::min(radius, Width(fillRect) * 0.5f);
    FillRoundRect(fillRect, fillRadius, Brush(fill));
}

void Renderer::DrawCheckGlyph(const D2D1_RECT_F& box, theme::ColorToken token) {
    ID2D1Brush* brush = Brush(token);
    if (brush == nullptr) {
        return;
    }
    // Vector path data from contract 3.5 in a 20x20 box: (5,10) -> (8.5,13.5) -> (15,6),
    // 2-DIP stroke, round caps and joins. Not an image or a glyph font.
    const D2D1_POINT_2F start{ box.left + 5.0f, box.top + 10.0f };
    const D2D1_POINT_2F corner{ box.left + 8.5f, box.top + 13.5f };
    const D2D1_POINT_2F end{ box.left + 15.0f, box.top + 6.0f };
    ID2D1StrokeStyle* style = m_roundStroke.Get();
    m_renderTarget->DrawLine(start, corner, brush, theme::kStrokeGlyph, style);
    m_renderTarget->DrawLine(corner, end, brush, theme::kStrokeGlyph, style);
}

void Renderer::DrawFolderGlyph(const D2D1_RECT_F& rect, theme::ColorToken token) {
    ID2D1Brush* brush = Brush(token);
    if (brush == nullptr) {
        return;
    }
    // 12x12 vector folder: tab plus body. No raster asset, no icon font.
    FillRect(Rect(rect.left + 1.0f, rect.top + 1.0f, rect.left + 5.0f, rect.top + 4.0f), brush);
    FillRoundRect(Rect(rect.left + 1.0f, rect.top + 3.0f, rect.left + 11.0f,
                       rect.top + 10.0f),
                  1.5f, brush);
}

void Renderer::DrawFileGlyph(const D2D1_RECT_F& rect, theme::ColorToken token) {
    ID2D1Brush* brush = Brush(token);
    if (brush == nullptr) {
        return;
    }
    // 12x12 vector page with a folded corner.
    const D2D1_RECT_F page =
        Rect(rect.left + 2.0f, rect.top + 1.0f, rect.left + 10.0f, rect.top + 11.0f);
    StrokeRoundRect(page, 1.0f, brush, theme::kStrokeControl);
    const D2D1_POINT_2F foldStart{ rect.left + 6.0f, rect.top + 1.0f };
    const D2D1_POINT_2F foldCorner{ rect.left + 10.0f, rect.top + 5.0f };
    m_renderTarget->DrawLine(foldStart, foldCorner, brush, theme::kStrokeControl, nullptr);
}

UiState Renderer::StateFor(UiHit hit, bool enabled, const UiModel& model) const noexcept {
    if (!enabled) {
        return UiState::Disabled;
    }
    if (model.pressed == hit) {
        return UiState::Pressed;
    }
    if (model.hovered == hit) {
        return UiState::Hover;
    }
    return UiState::Rest;
}

bool Renderer::IsFocused(UiHit hit, const UiModel& model) const noexcept {
    return model.focusVisible && model.focused == hit;
}

} // namespace ui
} // namespace supercopy
