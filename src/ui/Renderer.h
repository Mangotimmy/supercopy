#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <d2d1.h>
#include <dwrite.h>

#include <cstdint>
#include <string>
#include <vector>

#include "core/Common.h"
#include "core/JobItem.h"
#include "core/StateMachineHarness.h"
#include "Theme.h"

namespace supercopy {
namespace ui {

// Theme/animation enums from the design contract (docs/ui-redesign/02-design-system.md 9.1).
enum class ThemeMode { Light = 0, Dark = 1 };
enum class ButtonKind { Primary = 0, Secondary = 1, Tertiary = 2, Danger = 3 };
enum class UiState { Rest = 0, Hover = 1, Pressed = 2, Disabled = 3, Focused = 4 };

// Every clickable region in the window (all rectangles are in DIPs).
enum class UiHit {
    None,
    AddFiles,
    AddFolder,
    Remove,
    Clear,
    Browse,
    Copy,
    Move,
    AdvancedToggle,
    AdvancedVerify,
    AdvancedTimestamps,
    AdvancedAttributes,
    AdvancedAcl,
    AdvancedPolicy,
    AdvancedWorkersMinus,
    AdvancedWorkersPlus,
    Pause,
    Resume,
    Cancel,
    List,
    // Appended by the design contract (9.2): never renumber the values above.
    SourceField,
    DestinationField,
    RailModeCopy,
    RailModeMove,
    RailPolicyOverwrite,
    RailPolicySkip,
    RailPolicyRename,
    RailVerify,
    RailTimestamps,
    RailAttributes,
    RailAcl,
    RailWorkersMinus,
    RailWorkersPlus,
    EmptyAddFiles,
    EmptyAddFolder
};

struct HitResult {
    UiHit hit = UiHit::None;
    int row = -1;
};

// One view-model row supplied lazily so the renderer only formats visible rows.
struct RowView {
    std::wstring name;
    std::wstring status;
    float progress = -1.0f;
    bool isDirectory = false;
    bool selected = false;
    // Appended by the design contract (9.2); existing callers keep compiling.
    std::wstring sizeText;     // "1.2 GB" or empty (the renderer falls back to an em dash)
    std::wstring progressText; // "42%" or empty
    std::wstring fullPath;     // tooltip/accessibility; optional
};

class IRowSource {
public:
    virtual ~IRowSource() = default;
    virtual void GetRow(size_t index, RowView& out) const = 0;
};

// Layout of the main window in device-independent pixels (DIPs). Computed by MainWindow.
// The legacy fields stay for compatibility; the design-contract fields below are appended and
// default to empty so MainWindow keeps compiling until the layout rewrite lands.
struct Layout {
    D2D1_RECT_F client{};
    D2D1_RECT_F toolbar{};
    D2D1_RECT_F addFiles{};
    D2D1_RECT_F addFolder{};
    D2D1_RECT_F removeButton{};
    D2D1_RECT_F clearButton{};
    D2D1_RECT_F listFrame{};
    D2D1_RECT_F advancedToggle{};
    D2D1_RECT_F advancedPanel{};
    D2D1_RECT_F advancedVerify{};
    D2D1_RECT_F advancedTimestamps{};
    D2D1_RECT_F advancedAttributes{};
    D2D1_RECT_F advancedAcl{};
    D2D1_RECT_F advancedPolicy{};
    D2D1_RECT_F advancedWorkersMinus{};
    D2D1_RECT_F advancedWorkersPlus{};
    D2D1_RECT_F destinationLabel{};
    D2D1_RECT_F destinationBox{};
    D2D1_RECT_F browseButton{};
    D2D1_RECT_F copyButton{};
    D2D1_RECT_F moveButton{};
    D2D1_RECT_F statusStrip{};
    D2D1_RECT_F progressTrack{};
    D2D1_RECT_F pauseButton{};
    D2D1_RECT_F resumeButton{};
    D2D1_RECT_F cancelButton{};

    float rowHeight = 30.0f;
    int visibleRows = 0;
    bool advancedOpen = false;

    // ---- Design-contract additions (02-design-system.md 9.2), all defaulted ----
    D2D1_RECT_F commandRow{};
    D2D1_RECT_F sourceRow{}, sourceLabel{}, sourceField{};
    D2D1_RECT_F destinationRow{}, destinationField{};
    D2D1_RECT_F listHeader{}, listBody{};
    D2D1_RECT_F listHeaderName{}, listHeaderSize{}, listHeaderState{}, listHeaderProgress{};
    D2D1_RECT_F optionsRail{}, railTransfer{}, railMode{}, railPolicy{};
    D2D1_RECT_F railOptions{}, railVerify{}, railTimestamps{}, railAttributes{}, railAcl{};
    D2D1_RECT_F railPerformance{}, railWorkers{}, railWorkersMinus{}, railWorkersValue{},
        railWorkersPlus{};
    D2D1_RECT_F actionStrip{}, progressPercent{};
    D2D1_RECT_F stateText{}, detailText{};
    D2D1_RECT_F actionCopy{}, actionMove{}, actionPause{}, actionResume{}, actionCancel{};
    D2D1_RECT_F emptyState{}, emptyTitle{}, emptyBody{}, emptyAddFiles{}, emptyAddFolder{};
    float listHeaderHeight = 36.0f;
    float railWidth = 320.0f;
    // Rail scroll offset in DIPs (compact only, contract 3.9); 0 at regular sizes.
    float railScrollOffset = 0.0f;
    float actionClusterWidth = 300.0f;
    float statusHeight = 104.0f;
    bool compact = false;
    bool tight = false;
};

// One shared inset for the list content so drawing and hit-testing agree exactly (UI-8).
constexpr float kListContentInset = 1.0f;

inline bool RectIsEmpty(const D2D1_RECT_F& rect) noexcept {
    return rect.right <= rect.left || rect.bottom <= rect.top;
}

// Rows live in listBody once the new layout provides it; the legacy frame is the fallback.
inline const D2D1_RECT_F& ListBodyOf(const Layout& layout) noexcept {
    return RectIsEmpty(layout.listBody) ? layout.listFrame : layout.listBody;
}

inline D2D1_RECT_F ListRowRect(const Layout& layout, int visibleIndex) {
    const D2D1_RECT_F& body = ListBodyOf(layout);
    const float top = body.top + kListContentInset +
                      static_cast<float>(visibleIndex) * layout.rowHeight;
    return D2D1::RectF(body.left + kListContentInset, top, body.right - kListContentInset,
                       top + layout.rowHeight);
}

// Maps a client DIP y coordinate to an absolute row index, or -1 outside the list content.
inline int ListRowFromY(const Layout& layout, float dipY, int scrollOffset) {
    const D2D1_RECT_F& body = ListBodyOf(layout);
    const float top = body.top + kListContentInset;
    if (dipY < top || dipY >= body.bottom - kListContentInset) {
        return -1;
    }
    return scrollOffset + static_cast<int>((dipY - top) / layout.rowHeight);
}

// Everything the renderer needs to draw one frame (pure data, no engine access).
struct UiModel {
    std::wstring destination;
    std::wstring selectionText;
    std::wstring statusText;
    std::wstring speedText;
    std::wstring etaText;
    std::wstring stateText;

    size_t itemCount = 0;
    uint64_t totalBytes = 0;
    float progress01 = 0.0f;

    bool running = false;
    bool paused = false;
    bool advancedOpen = false;
    bool advancedEnabled = true;

    size_t rowCount = 0;
    int scrollOffset = 0;

    bool canAdd = true;
    bool canRemove = false;
    bool canClear = false;
    bool canBrowse = true;
    bool canStart = false;
    bool canPause = false;
    bool canResume = false;
    bool canCancel = false;

    bool hasVerify = false;
    bool hasTimestamps = true;
    bool hasAttributes = true;
    bool hasAcl = false;
    int policyIndex = 0; // 0 = overwrite, 1 = skip, 2 = rename
    int workers = 0;     // 0 = auto

    // ---- Design-contract additions (02-design-system.md 9.2), all defaulted ----
    std::wstring sourceSummary;    // line 1
    std::wstring sourceHint;       // line 2; empty in compact
    std::wstring destinationHint;  // placeholder (the native EDIT shows it in v1)
    std::wstring selectionSummary; // command row right text
    std::wstring progressDetail;   // status detail line
    std::wstring emptyTitle;       // "No items yet"
    std::wstring emptyBody;        // "Add files or folders, then choose a destination."
    ThemeMode theme = ThemeMode::Light;
    bool reducedMotion = false;
    bool highContrast = false;
    UiHit hovered = UiHit::None;
    UiHit focused = UiHit::None;
    bool focusVisible = false;
    bool destinationValid = true;
    bool destinationEnabled = true; // false while running: sunken field, no hit

    // ---- Additive interaction/outcome detail the renderer needs to paint states ----
    // These default to "nothing hovered/pressed", so an old caller renders the rest state.
    UiHit pressed = UiHit::None;
    int hoveredRow = -1;  // absolute row index under the pointer, -1 = none
    int focusedRow = -1;  // absolute row index with keyboard focus, -1 = none
    int modeIndex = 0;    // 0 = copy, 1 = move (Transfer segmented control)
    bool failed = false;    // terminal Failed state (progress fill danger)
    bool cancelled = false; // terminal Cancelled state (progress fill warning)
};

class Renderer {
public:
    Renderer();
    ~Renderer();

    Renderer(const Renderer&) = delete;
    Renderer& operator=(const Renderer&) = delete;

    // Device-independent initialization: D2D factory, DirectWrite factory, text formats.
    bool Initialize();

    // Draws one frame. Returns S_OK on success, D2DERR_RECREATE_TARGET when the caller must
    // discard device resources and repaint, or another failure HRESULT.
    HRESULT Draw(HWND hwnd, const Layout& layout, const UiModel& model, const IRowSource& rows);

    void OnSize(UINT pixelWidth, UINT pixelHeight);
    void OnDpiChanged(UINT dpi, HWND hwnd);
    // Drops device-dependent objects (render target + cached brushes) but keeps the
    // device-independent DirectWrite text formats (UI-14).
    void ReleaseDeviceResources();

    // Test-only failure injection used by the headless self-test to prove the harness fails
    // on a real renderer error (UI-4/UI-5). Inert unless explicitly enabled.
    void SetInjectedFailure(HRESULT hr) { m_injectedFailure = hr; }
    void ClearInjectedFailure() { m_injectedFailure = S_OK; }

    D2D1_POINT_2F PixelToDip(POINT pixel) const;
    UINT Dpi() const { return m_dpi; }

    // Tooltip support (contract 3.2/3.8, t9): natural width of a string in the renderer's body
    // (14/400) or caption (12/400) DirectWrite style, in DIPs. Returns false when the text
    // formats are not initialized yet. Additive: drawing behaviour is unchanged.
    bool MeasureTextWidth(const std::wstring& text, bool caption, float& widthDip) const;
    HRESULT LastError() const { return m_lastError; }
    bool HasError() const { return FAILED(m_lastError); }
    void ClearError() { m_lastError = S_OK; }

private:
    // ---- Text ----
    enum class FontRole {
        Display = 0,
        Title,
        Body,
        BodyWrap,
        BodyStrong,
        Caption,
        CaptionStrong,
        Micro,
        Count
    };
    enum class TextAlign { Leading = 0, Center, Trailing, Count };

    static constexpr int kFontRoleCount = static_cast<int>(FontRole::Count);
    static constexpr int kTextAlignCount = static_cast<int>(TextAlign::Count);

    struct BrushSet {
        ComPtr<ID2D1SolidColorBrush> brushes[theme::kColorTokenCount];

        ID2D1SolidColorBrush* Get(theme::ColorToken token) const noexcept {
            return brushes[theme::TokenIndex(token)].Get();
        }
    };

    bool EnsureRenderTarget(HWND hwnd);
    bool EnsureTextFormats();
    bool EnsureBrushes();

    HRESULT CreateTextFormat(const theme::TextStyle& style, bool wrap,
                             DWRITE_TEXT_ALIGNMENT align, IDWriteTextFormat** outFormat) const;

    IDWriteTextFormat* Format(FontRole role, TextAlign align) const noexcept;
    IDWriteInlineObject* TrimmingSign(FontRole role) const noexcept;
    ID2D1SolidColorBrush* Brush(theme::ColorToken token) const noexcept;
    const BrushSet& ActiveBrushes(const UiModel& model) const noexcept;

    // ---- Regions ----
    void DrawCommandRow(const Layout& layout, const UiModel& model);
    void DrawForm(const Layout& layout, const UiModel& model);
    void DrawList(const Layout& layout, const UiModel& model, const IRowSource& rows);
    void DrawOptionsRail(const Layout& layout, const UiModel& model);
    void DrawLegacyAdvanced(const Layout& layout, const UiModel& model);
    void DrawStatusStrip(const Layout& layout, const UiModel& model);

    // ---- Primitives ----
    void FillRect(const D2D1_RECT_F& rect, ID2D1Brush* brush);
    void FillRoundRect(const D2D1_RECT_F& rect, float radius, ID2D1Brush* brush);
    void StrokeRect(const D2D1_RECT_F& rect, ID2D1Brush* brush, float width);
    void StrokeRoundRect(const D2D1_RECT_F& rect, float radius, ID2D1Brush* brush, float width);
    void DrawCard(const D2D1_RECT_F& rect, const wchar_t* title);
    void DrawString(const std::wstring& text, FontRole role, TextAlign align,
                    const D2D1_RECT_F& rect, theme::ColorToken token, bool ellipsis = false,
                    bool tabular = false);
    void DrawFocusRing(const D2D1_RECT_F& rect, float radius);
    void DrawFocusRingInside(const D2D1_RECT_F& rect);
    void DrawButton(const D2D1_RECT_F& rect, const std::wstring& label, ButtonKind kind,
                    UiState state, bool focused, bool enabled, bool dangerText = false);
    void DrawCheckbox(const D2D1_RECT_F& rect, const std::wstring& label, bool checked,
                      bool enabled, bool focused, UiState state);
    void DrawSegmented(const D2D1_RECT_F& rect, const wchar_t* const* labels, int count,
                       int selected, bool enabled, bool focused, int hoveredIndex,
                       int pressedIndex, bool compactText);
    void DrawStepper(const D2D1_RECT_F& minus, const D2D1_RECT_F& value,
                     const D2D1_RECT_F& plus, const UiModel& model);
    void DrawStepperGlyph(const D2D1_RECT_F& button, bool plus, theme::ColorToken token);
    void DrawProgressBar(const D2D1_RECT_F& rect, float fraction, theme::ColorToken fill);
    void DrawCheckGlyph(const D2D1_RECT_F& box, theme::ColorToken token);
    void DrawFolderGlyph(const D2D1_RECT_F& rect, theme::ColorToken token);
    void DrawFileGlyph(const D2D1_RECT_F& rect, theme::ColorToken token);

    // ---- State helpers ----
    UiState StateFor(UiHit hit, bool enabled, const UiModel& model) const noexcept;
    bool IsFocused(UiHit hit, const UiModel& model) const noexcept;

    ComPtr<ID2D1Factory> m_factory;
    ComPtr<IDWriteFactory> m_writeFactory;
    ComPtr<ID2D1HwndRenderTarget> m_renderTarget;
    ComPtr<ID2D1StrokeStyle> m_roundStroke;
    ComPtr<IDWriteTypography> m_tabularFigures;
    ComPtr<IDWriteInlineObject> m_ellipsisBody;
    ComPtr<IDWriteInlineObject> m_ellipsisCaption;

    std::wstring m_fontFamily;
    ComPtr<IDWriteTextFormat> m_formats[kFontRoleCount][kTextAlignCount];

    // Three cached brush palettes: light, dark (reserved) and high contrast. They are device
    // dependent and rebuilt with the render target (contract 2.1/9).
    BrushSet m_brushes[3];
    theme::Palette m_paletteColors[3];
    bool m_brushesReady = false;
    const BrushSet* m_activeBrushes = nullptr;
    bool m_highContrast = false;

    UINT m_dpi = 96;
    UINT m_pixelWidth = 0;
    UINT m_pixelHeight = 0;
    bool m_noClientArea = false;
    HRESULT m_injectedFailure = S_OK;
    HRESULT m_lastError = S_OK;
};

} // namespace ui
} // namespace supercopy
