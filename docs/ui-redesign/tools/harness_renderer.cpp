#include <windows.h>
#include <d2d1.h>
#include <dwrite.h>

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <string>
#include <vector>

#include "core/Common.h"
#include "core/JobItem.h"
#include "core/StateMachineHarness.h"
#include "ui/Theme.h"

// Test-only access to the cached render target so the smoke test can read the D2D surface
// back through ID2D1GdiInteropRenderTarget. This never runs in the product build.
#define private public
#include "ui/Renderer.h"
#undef private

using namespace supercopy::ui;
using supercopy::ComPtr;

namespace {
void CaptureToBmp(Renderer& renderer, const Layout& layout, const UiModel& model,
                  const IRowSource& rows, UINT dpi, const wchar_t* path) {
    const int widthPx = static_cast<int>(
        std::lround(theme::Width(layout.client) * static_cast<float>(dpi) / 96.0f));
    const int heightPx = static_cast<int>(
        std::lround(theme::Height(layout.client) * static_cast<float>(dpi) / 96.0f));

    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = widthPx;
    info.bmiHeader.biHeight = -heightPx;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    void* bits = nullptr;
    HBITMAP dib = CreateDIBSection(nullptr, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
    if (dib == nullptr || bits == nullptr) {
        std::printf("capture: DIB failed\n");
        return;
    }
    HDC memory = CreateCompatibleDC(nullptr);
    HGDIOBJ previous = SelectObject(memory, dib);

    ComPtr<ID2D1DCRenderTarget> target;
    D2D1_RENDER_TARGET_PROPERTIES properties = D2D1::RenderTargetProperties();
    properties.dpiX = static_cast<float>(dpi);
    properties.dpiY = static_cast<float>(dpi);
    properties.pixelFormat =
        D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_PREMULTIPLIED);
    HRESULT hr = renderer.m_factory->CreateDCRenderTarget(&properties, target.GetAddressOf());
    if (FAILED(hr)) {
        std::printf("capture: CreateDCRenderTarget hr=0x%08lX\n", static_cast<unsigned long>(hr));
        SelectObject(memory, previous);
        DeleteObject(dib);
        DeleteDC(memory);
        return;
    }
    RECT rect{ 0, 0, widthPx, heightPx };
    target->BindDC(memory, &rect);

    renderer.ReleaseDeviceResources();
    renderer.m_renderTarget.Attach(reinterpret_cast<ID2D1HwndRenderTarget*>(target.Detach()));
    hr = renderer.Draw(nullptr, layout, model, rows);
    renderer.ReleaseDeviceResources();
    if (hr != S_OK) {
        std::printf("capture: Draw hr=0x%08lX\n", static_cast<unsigned long>(hr));
    }

    if (FILE* file = _wfopen(path, L"wb")) {
        BITMAPFILEHEADER fileHeader{};
        fileHeader.bfType = 0x4D42;
        fileHeader.bfOffBits = sizeof(BITMAPFILEHEADER) + sizeof(BITMAPINFOHEADER);
        const size_t stride = static_cast<size_t>(widthPx) * 4u;
        fileHeader.bfSize = fileHeader.bfOffBits + static_cast<DWORD>(stride * heightPx);
        fwrite(&fileHeader, sizeof(fileHeader), 1, file);
        fwrite(&info.bmiHeader, sizeof(BITMAPINFOHEADER), 1, file);
        fwrite(bits, 1, stride * static_cast<size_t>(heightPx), file);
        fclose(file);
        std::printf("saved %ls (%dx%d)\n", path, widthPx, heightPx);
    }

    SelectObject(memory, previous);
    DeleteObject(dib);
    DeleteDC(memory);
}
} // namespace

namespace {

struct RowSource : IRowSource {
    std::vector<RowView> rows;
    void GetRow(size_t index, RowView& out) const override {
        if (index < rows.size()) {
            out = rows[index];
        } else {
            out = RowView{};
        }
    }
};

Layout MakeRegularLayout(float width, float height, bool compact) {
    Layout layout;
    layout.client = theme::Rect(0.0f, 0.0f, width, height);
    layout.rowHeight = theme::kRowHeight;
    const float margin = compact ? 12.0f : 24.0f;
    const float commandHeight = compact ? 40.0f : 44.0f;
    const float commandTop = compact ? 8.0f : 16.0f;
    const float sourceTop = commandTop + commandHeight + (compact ? 8.0f : 8.0f);
    const float sourceHeight = compact ? 44.0f : 56.0f;
    const float destTop = sourceTop + sourceHeight + 4.0f;
    const float destHeight = compact ? 36.0f : 40.0f;
    const float bodyTop = destTop + destHeight + 8.0f;
    const float stripHeight = compact ? 88.0f : 104.0f;
    const float stripTop = height - stripHeight - (compact ? 8.0f : 16.0f);
    const float bodyHeight = stripTop - 8.0f - bodyTop;
    const float railWidth = compact ? 236.0f : (width < 1040.0f ? 288.0f : 320.0f);
    const float contentWidth = width - 2.0f * margin;
    const float leftWidth = contentWidth - railWidth - (compact ? 12.0f : 24.0f);

    layout.commandRow = theme::Rect(margin, commandTop, margin + contentWidth, commandTop + commandHeight);
    layout.addFiles = theme::Rect(margin, commandTop + 6.0f, margin + 128.0f, commandTop + 6.0f + 32.0f);
    layout.addFolder = theme::Rect(margin + 136.0f, commandTop + 6.0f, margin + 264.0f, commandTop + 6.0f + 32.0f);
    layout.removeButton = theme::Rect(margin + 272.0f, commandTop + 6.0f, margin + 368.0f, commandTop + 6.0f + 32.0f);
    layout.clearButton = theme::Rect(margin + 376.0f, commandTop + 6.0f, margin + 456.0f, commandTop + 6.0f + 32.0f);

    layout.sourceRow = theme::Rect(margin, sourceTop, margin + contentWidth, sourceTop + sourceHeight);
    layout.sourceLabel = theme::Rect(margin, sourceTop, margin + 96.0f, sourceTop + sourceHeight);
    layout.sourceField = theme::Rect(margin + 108.0f, sourceTop, margin + contentWidth, sourceTop + sourceHeight);

    layout.destinationRow = theme::Rect(margin, destTop, margin + contentWidth, destTop + destHeight);
    layout.destinationLabel = theme::Rect(margin, destTop, margin + 96.0f, destTop + destHeight);
    layout.destinationField = theme::Rect(margin + 108.0f, destTop, margin + contentWidth - 108.0f, destTop + destHeight);
    layout.browseButton = theme::Rect(margin + contentWidth - 96.0f, destTop, margin + contentWidth, destTop + destHeight);

    const float railX = margin + leftWidth + (compact ? 12.0f : 24.0f);
    layout.listFrame = theme::Rect(margin, bodyTop, margin + leftWidth, bodyTop + bodyHeight);
    layout.listHeader = theme::Rect(margin, bodyTop, margin + leftWidth, bodyTop + 36.0f);
    layout.listBody = theme::Rect(margin, bodyTop + 36.0f, margin + leftWidth, bodyTop + bodyHeight);
    layout.optionsRail = theme::Rect(railX, bodyTop, railX + railWidth, bodyTop + bodyHeight);
    layout.railWidth = railWidth;

    const float railTransferHeight = 128.0f;
    layout.railTransfer = theme::Rect(railX, bodyTop, railX + railWidth, bodyTop + railTransferHeight);
    layout.railMode = theme::Rect(railX + 8.0f, bodyTop + 28.0f, railX + 208.0f, bodyTop + 60.0f);
    layout.railPolicy = theme::Rect(railX + 8.0f, bodyTop + 88.0f, railX + railWidth - 8.0f, bodyTop + 120.0f);
    layout.railOptions = theme::Rect(railX, bodyTop + 136.0f, railX + railWidth, bodyTop + 240.0f);
    const float colWidth = (railWidth - 24.0f) / 2.0f;
    layout.railVerify = theme::Rect(railX + 8.0f, bodyTop + 164.0f, railX + 8.0f + colWidth, bodyTop + 196.0f);
    layout.railTimestamps = theme::Rect(railX + 16.0f + colWidth, bodyTop + 164.0f, railX + 16.0f + 2.0f * colWidth, bodyTop + 196.0f);
    layout.railAttributes = theme::Rect(railX + 8.0f, bodyTop + 200.0f, railX + 8.0f + colWidth, bodyTop + 232.0f);
    layout.railAcl = theme::Rect(railX + 16.0f + colWidth, bodyTop + 200.0f, railX + 16.0f + 2.0f * colWidth, bodyTop + 232.0f);
    layout.railPerformance = theme::Rect(railX, bodyTop + 248.0f, railX + railWidth, bodyTop + 316.0f);
    layout.railWorkers = theme::Rect(railX + 8.0f, bodyTop + 276.0f, railX + 136.0f, bodyTop + 308.0f);
    layout.railWorkersMinus = theme::Rect(railX + 8.0f, bodyTop + 276.0f, railX + 40.0f, bodyTop + 308.0f);
    layout.railWorkersValue = theme::Rect(railX + 40.0f, bodyTop + 276.0f, railX + 104.0f, bodyTop + 308.0f);
    layout.railWorkersPlus = theme::Rect(railX + 104.0f, bodyTop + 276.0f, railX + 136.0f, bodyTop + 308.0f);

    layout.actionStrip = theme::Rect(0.0f, stripTop, width, stripTop + stripHeight);
    layout.progressTrack = theme::Rect(margin, stripTop + 20.0f, margin + leftWidth - 116.0f, stripTop + 28.0f);
    layout.progressPercent = theme::Rect(margin + leftWidth - 108.0f, stripTop + 14.0f, margin + leftWidth - 64.0f, stripTop + 30.0f);
    layout.stateText = theme::Rect(margin, stripTop + 36.0f, margin + leftWidth, stripTop + 60.0f);
    layout.detailText = theme::Rect(margin, stripTop + 62.0f, margin + leftWidth, stripTop + 80.0f);
    layout.actionClusterWidth = 300.0f;
    layout.actionCopy = theme::Rect(width - 324.0f, stripTop + 34.0f, width - 192.0f, stripTop + 70.0f);
    layout.actionMove = theme::Rect(width - 184.0f, stripTop + 34.0f, width - 72.0f, stripTop + 70.0f);
    layout.actionPause = theme::Rect(width - 288.0f, stripTop + 34.0f, width - 176.0f, stripTop + 70.0f);
    layout.actionResume = theme::Rect(width - 288.0f, stripTop + 34.0f, width - 176.0f, stripTop + 70.0f);
    layout.actionCancel = theme::Rect(width - 168.0f, stripTop + 34.0f, width - 72.0f, stripTop + 70.0f);

    const float centerX = (layout.listBody.left + layout.listBody.right) * 0.5f;
    const float titleY = layout.listBody.top + 60.0f;
    layout.emptyTitle = theme::Rect(centerX - 180.0f, titleY, centerX + 180.0f, titleY + 28.0f);
    layout.emptyBody = theme::Rect(centerX - 180.0f, titleY + 32.0f, centerX + 180.0f, titleY + 76.0f);
    layout.emptyAddFiles = theme::Rect(centerX - 136.0f, titleY + 84.0f, centerX - 8.0f, titleY + 116.0f);
    layout.emptyAddFolder = theme::Rect(centerX + 8.0f, titleY + 84.0f, centerX + 136.0f, titleY + 116.0f);
    const bool wideList = leftWidth >= 640.0f;
    const float colPad = 12.0f;
    const float colGap = wideList ? 12.0f : 8.0f;
    const float sizeW = wideList ? 88.0f : 72.0f;
    const float stateW = wideList ? 96.0f : 80.0f;
    const float progressW = wideList ? 120.0f : 96.0f;
    float colRight = layout.listFrame.right - colPad;
    layout.listHeaderProgress = theme::Rect(colRight - progressW, bodyTop, colRight, bodyTop + 36.0f);
    colRight -= progressW + colGap;
    layout.listHeaderState = theme::Rect(colRight - stateW, bodyTop, colRight, bodyTop + 36.0f);
    colRight -= stateW + colGap;
    layout.listHeaderSize = theme::Rect(colRight - sizeW, bodyTop, colRight, bodyTop + 36.0f);
    colRight -= sizeW + colGap;
    layout.listHeaderName = theme::Rect(layout.listFrame.left + colPad, bodyTop, colRight, bodyTop + 36.0f);
    layout.compact = compact;
    layout.visibleRows = static_cast<int>(theme::Height(layout.listBody) / theme::kRowHeight);
    return layout;
}

Layout MakeLegacyLayout(float width, float height) {
    Layout layout;
    layout.client = theme::Rect(0.0f, 0.0f, width, height);
    layout.rowHeight = 30.0f;
    layout.toolbar = theme::Rect(0.0f, 0.0f, width, 42.0f);
    layout.addFiles = theme::Rect(10.0f, 6.0f, 102.0f, 36.0f);
    layout.addFolder = theme::Rect(110.0f, 6.0f, 214.0f, 36.0f);
    layout.removeButton = theme::Rect(222.0f, 6.0f, 306.0f, 36.0f);
    layout.clearButton = theme::Rect(314.0f, 6.0f, 384.0f, 36.0f);
    layout.statusStrip = theme::Rect(0.0f, height - 78.0f, width, height);
    layout.progressTrack = theme::Rect(10.0f, layout.statusStrip.top + 12.0f, width - 10.0f, layout.statusStrip.top + 20.0f);
    layout.cancelButton = theme::Rect(width - 92.0f, height - 40.0f, width - 10.0f, height - 12.0f);
    layout.resumeButton = theme::Rect(layout.cancelButton.left - 90.0f, height - 40.0f, layout.cancelButton.left - 8.0f, height - 12.0f);
    layout.pauseButton = theme::Rect(layout.resumeButton.left - 80.0f, height - 40.0f, layout.resumeButton.left - 8.0f, height - 12.0f);
    layout.copyButton = theme::Rect(10.0f, height - 114.0f, 140.0f, height - 78.0f);
    layout.moveButton = theme::Rect(150.0f, height - 114.0f, 280.0f, height - 78.0f);
    layout.destinationLabel = theme::Rect(10.0f, height - 168.0f, 94.0f, height - 134.0f);
    layout.browseButton = theme::Rect(width - 106.0f, height - 166.0f, width - 10.0f, height - 136.0f);
    layout.destinationBox = theme::Rect(104.0f, height - 166.0f, layout.browseButton.left - 10.0f, height - 136.0f);
    layout.listFrame = theme::Rect(10.0f, 52.0f, width - 10.0f, height - 188.0f);
    layout.visibleRows = static_cast<int>(theme::Height(layout.listFrame) / layout.rowHeight);
    return layout;
}

RowSource MakeRows(int count) {
    RowSource source;
    for (int index = 0; index < count; ++index) {
        RowView row;
        row.name = index == 0 ? L"A very long file name that must be ellipsized before the Size column - report final.pdf"
                              : (index == 1 ? L"Photos\\" : L"document_" + std::to_wstring(index) + L".docx");
        row.status = index == 2 ? L"Copying" : (index == 3 ? L"Done" : (index == 4 ? L"Failed" : L"Pending"));
        row.progress = index == 2 ? 0.42f : (index == 3 ? 1.0f : -1.0f);
        row.isDirectory = index == 1;
        row.selected = index == 0 || index == 3;
        row.sizeText = index == 1 ? L"" : L"1.2 GB";
        source.rows.push_back(row);
    }
    return source;
}

int RunCase(Renderer& renderer, HWND hwnd, UINT dpi, int width, int height, const Layout& layout,
            const UiModel& model, const IRowSource& rows, const char* label) {
    renderer.OnDpiChanged(dpi, hwnd);
    const HRESULT hr = renderer.Draw(hwnd, layout, model, rows);
    if (hr != S_OK) {
        std::printf("FAIL %s dpi=%u hr=0x%08lX\n", label, dpi, static_cast<unsigned long>(hr));
        return 1;
    }
    std::printf("ok   %s dpi=%u (%dx%d)\n", label, dpi, width, height);
    return 0;
}

} // namespace

int main() {
    WNDCLASSEXW windowClass{};
    windowClass.cbSize = sizeof(windowClass);
    windowClass.lpfnWndProc = DefWindowProcW;
    windowClass.hInstance = GetModuleHandleW(nullptr);
    windowClass.lpszClassName = L"SuperCopyRendererSmokeTest";
    if (RegisterClassExW(&windowClass) == 0) {
        std::printf("RegisterClassExW failed: %lu\n", GetLastError());
        return 2;
    }
    HWND hwnd = CreateWindowExW(0, windowClass.lpszClassName, L"renderer smoke test",
                                WS_OVERLAPPEDWINDOW, 0, 0, 1200, 800, nullptr, nullptr,
                                windowClass.hInstance, nullptr);
    if (hwnd == nullptr) {
        std::printf("CreateWindowExW failed: %lu\n", GetLastError());
        return 2;
    }

    Renderer renderer;
    if (!renderer.Initialize()) {
        std::printf("Renderer::Initialize failed\n");
        return 3;
    }
    std::printf("font-family=%ls\n", renderer.m_fontFamily.c_str());

    int failures = 0;
    const RowSource rows = MakeRows(12);
    const RowSource noRows;

    UiModel empty;
    empty.sourceSummary = L"No items";
    empty.sourceHint = L"Drop files/folders or use Add Files";
    empty.selectionText = L"No items";
    empty.selectionSummary = L"No items";
    empty.stateText = L"Ready";
    empty.emptyTitle = L"No items yet";
    empty.emptyBody = L"Add files or folders, then choose a destination.";

    UiModel populated = empty;
    populated.sourceSummary = L"12 items \u00B7 5.4 GB";
    populated.selectionSummary = L"2 selected \u00B7 2.4 GB of 5.4 GB";
    populated.progressDetail = L"1.2 GB / 5.4 GB \u00B7 320 MB/s \u00B7 12 s remaining \u00B7 2/9 files";
    populated.itemCount = 12;
    populated.rowCount = rows.rows.size();
    populated.canStart = true;
    populated.canRemove = true;
    populated.canClear = true;
    populated.destination = L"C:\\Users\\Atszl\\Desktop\\out";
    populated.destinationHint = L"Choose a destination folder";

    UiModel running = populated;
    running.running = true;
    running.canStart = false;
    running.canPause = true;
    running.canCancel = true;
    running.progress01 = 0.42f;
    running.stateText = L"Copying";
    running.hovered = UiHit::Copy;
    running.focused = UiHit::Cancel;
    running.focusVisible = true;

    UiModel paused = running;
    paused.paused = true;
    paused.canPause = false;
    paused.canResume = true;
    paused.stateText = L"Paused";

    UiModel failed = populated;
    failed.failed = true;
    failed.stateText = L"Failed";
    failed.progress01 = 1.0f;
    failed.progressDetail = L"7/9 files \u00B7 2 failed";

    UiModel focused = populated;
    focused.focusVisible = true;
    focused.focused = UiHit::List;
    focused.focusedRow = 0;
    focused.hovered = UiHit::RailModeMove;
    focused.pressed = UiHit::RailWorkersPlus;
    focused.hasVerify = true;

    UiModel dark = populated;
    dark.theme = ThemeMode::Dark;

    UiModel highContrast = populated;
    highContrast.highContrast = true;

    const Layout layout880 = MakeRegularLayout(880.0f, 620.0f, false);
    const Layout layout1120 = MakeRegularLayout(1120.0f, 760.0f, false);
    const Layout layout720 = MakeRegularLayout(720.0f, 450.0f, true);
    const Layout legacy = MakeLegacyLayout(1000.0f, 700.0f);

    for (UINT dpi : { 96u, 120u, 144u, 192u }) {
        failures += RunCase(renderer, hwnd, dpi, 880, 620, layout880, empty, noRows, "880x620 empty");
        failures += RunCase(renderer, hwnd, dpi, 880, 620, layout880, populated, rows, "880x620 rows");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, running, rows, "1120x760 running");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, paused, rows, "1120x760 paused");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, failed, rows, "1120x760 failed");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, focused, rows, "1120x760 focus/hover");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, dark, rows, "1120x760 dark-reserved");
        failures += RunCase(renderer, hwnd, dpi, 1120, 760, layout1120, highContrast, rows, "1120x760 high-contrast");
        failures += RunCase(renderer, hwnd, dpi, 720, 450, layout720, populated, rows, "720x450 compact");
        failures += RunCase(renderer, hwnd, dpi, 1000, 700, legacy, populated, rows, "legacy pre-t4 layout");
    }

    // Text formats are device-independent: the cache pointer must survive a device reset and
    // a repaint must reuse it (contract 2.2 / UI-14).
    IDWriteTextFormat* bodyFormatBefore = renderer.m_formats[2][0].Get();
    renderer.ReleaseDeviceResources();
    failures += RunCase(renderer, hwnd, 144, 1120, 760, layout1120, populated, rows, "after device loss");
    std::printf("text-format-cached=%d\n",
                renderer.m_formats[2][0].Get() == bodyFormatBefore ? 1 : 0);
    std::printf("tabular-figures=%d\n", renderer.m_tabularFigures ? 1 : 0);

    // Offscreen D2D captures for visual inspection (DC render target, no screen needed).
    Renderer captureRenderer;
    if (captureRenderer.Initialize()) {
        const std::wstring base = L"C:\\Users\\Atszl\\AppData\\Local\\Temp\\scui_harness\\";
        CaptureToBmp(captureRenderer, layout1120, empty, noRows, 96,
                     (base + L"a1_1120_empty.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, populated, rows, 96,
                     (base + L"a2_1120_rows.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, running, rows, 96,
                     (base + L"a3_1120_running.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, failed, rows, 96,
                     (base + L"a5_1120_failed.bmp").c_str());
        CaptureToBmp(captureRenderer, layout880, populated, rows, 96,
                     (base + L"a6_880_rows.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, focused, rows, 96,
                     (base + L"a13_1120_states.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, paused, rows, 96,
                     (base + L"a4_1120_paused.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, populated, rows, 120,
                     (base + L"a7_1120_rows_125pct.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, populated, rows, 144,
                     (base + L"a8_1120_rows_150pct.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, populated, rows, 192,
                     (base + L"a9_1120_rows_200pct.bmp").c_str());
        CaptureToBmp(captureRenderer, layout720, populated, rows, 192,
                     (base + L"a10_720x450_compact_200pct.bmp").c_str());
        Layout layout720x420 = layout720;
        layout720x420.client.bottom = 420.0f;
        CaptureToBmp(captureRenderer, layout720x420, populated, rows, 192,
                     (base + L"a10_720x420_compact_workarea.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, highContrast, rows, 96,
                     (base + L"a17_1120_highcontrast.bmp").c_str());
        CaptureToBmp(captureRenderer, layout1120, dark, rows, 96,
                     (base + L"a18_1120_dark_reserved.bmp").c_str());
        CaptureToBmp(captureRenderer, layout720, populated, rows, 96,
                     (base + L"a10_720_compact.bmp").c_str());
        CaptureToBmp(captureRenderer, layout720, empty, noRows, 96,
                     (base + L"a10c_720_compact_empty.bmp").c_str());
        CaptureToBmp(captureRenderer, legacy, populated, rows, 96,
                     (base + L"legacy_1000_rows.bmp").c_str());
        Layout compactScrolled = layout720;
        compactScrolled.railScrollOffset = 60.0f;
        CaptureToBmp(captureRenderer, compactScrolled, populated, rows, 96,
                     (base + L"a10b_720_compact_scrolled.bmp").c_str());
        UiModel buttonStates = populated;
        buttonStates.hovered = UiHit::Clear;
        buttonStates.pressed = UiHit::Copy;
        buttonStates.focused = UiHit::AddFolder;
        buttonStates.focusVisible = true;
        buttonStates.canAdd = true;
        CaptureToBmp(captureRenderer, layout1120, buttonStates, rows, 96,
                     (base + L"button_states.bmp").c_str());
        UiModel invalid = populated;
        invalid.destinationValid = false;
        invalid.focused = UiHit::DestinationField;
        invalid.focusVisible = true;
        invalid.hovered = UiHit::RailVerify;
        CaptureToBmp(captureRenderer, layout1120, invalid, rows, 96,
                     (base + L"focus_dest_invalid.bmp").c_str());
    }

    DestroyWindow(hwnd);
    UnregisterClassW(windowClass.lpszClassName, windowClass.hInstance);
    std::printf(failures == 0 ? "ALL RENDER CASES PASSED\n" : "FAILURES=%d\n", failures);
    return failures == 0 ? 0 : 1;
}
