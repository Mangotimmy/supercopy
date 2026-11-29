#include <windows.h>
#include <commctrl.h>
#include <d2d1.h>
#include <dwrite.h>

#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "core/Common.h"
#include "core/CopyEngine.h"
#include "core/JobItem.h"
#include "core/Settings.h"
#include "core/StateMachineHarness.h"
#include "core/Updater.h"
#include "ui/Renderer.h"
#include "ui/Theme.h"
#include "ui/TrayIcon.h"

// Test-only access to inspect the computed layout, menu and hit-testing of the real window.
#define private public
#define protected public
#include "ui/MainWindow.h"
#undef private
#undef protected

#include "renderer_access.h"

using namespace supercopy;
using namespace supercopy::ui;

namespace {

int g_failures = 0;

void ExpectRect(const char* name, const D2D1_RECT_F& got, float left, float top, float right,
                float bottom) {
    const double tolerance = 1.0;
    if (std::fabs(got.left - left) > tolerance || std::fabs(got.top - top) > tolerance ||
        std::fabs(got.right - right) > tolerance || std::fabs(got.bottom - bottom) > tolerance) {
        std::printf("FAIL rect %s: got (%.1f,%.1f,%.1f,%.1f) want (%.1f,%.1f,%.1f,%.1f)\n", name,
                    got.left, got.top, got.right, got.bottom, left, top, right, bottom);
        ++g_failures;
    }
}

void ExpectInt(const char* name, long long got, long long want) {
    if (got != want) {
        std::printf("FAIL int %s: got %lld want %lld\n", name, got, want);
        ++g_failures;
    }
}

void ExpectTrue(const char* name, bool condition) {
    if (!condition) {
        std::printf("FAIL bool %s\n", name);
        ++g_failures;
    }
}

void ExpectFloat(const char* name, double got, double want, double tolerance = 0.5) {
    if (std::fabs(got - want) > tolerance) {
        std::printf("FAIL float %s: got %.3f want %.3f\n", name, got, want);
        ++g_failures;
    }
}

void SetClientSize(HWND hwnd, int pixelWidth, int pixelHeight) {
    RECT rect{ 0, 0, pixelWidth, pixelHeight };
    const DWORD style = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE));
    const DWORD exStyle = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE));
    AdjustWindowRectEx(&rect, style, TRUE, exStyle);
    // SWP_NOSENDCHANGING bypasses the WM_GETMINMAXINFO min-size clamp so the test can force
    // the compact/tight client sizes that a small work area would allow.
    SetWindowPos(hwnd, nullptr, 0, 0, rect.right - rect.left, rect.bottom - rect.top,
                 SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING);
}

void ApplySize(MainWindow& window, HWND hwnd, UINT dpi, float dipWidth, float dipHeight) {
    window.m_dpi = dpi;
    window.UpdateEditFont();
    window.m_renderer.OnDpiChanged(dpi, hwnd);
    const float scale = static_cast<float>(dpi) / 96.0f;
    SetClientSize(hwnd, static_cast<int>(std::lround(dipWidth * scale)),
                  static_cast<int>(std::lround(dipHeight * scale)));
    window.ComputeLayout();
    window.UpdateEditPosition();
}

POINT DipPoint(UINT dpi, float x, float y) {
    const float scale = static_cast<float>(dpi) / 96.0f;
    return POINT{ static_cast<LONG>(std::lround(x * scale)),
                  static_cast<LONG>(std::lround(y * scale)) };
}

void SaveBmp(const wchar_t* path, int width, int height,
             const std::vector<unsigned char>& bgra) {
    if (width <= 0 || height <= 0) {
        return;
    }
    const size_t stride = static_cast<size_t>(width) * 4u;
    BITMAPFILEHEADER fileHeader{};
    fileHeader.bfType = 0x4D42;
    fileHeader.bfOffBits = sizeof(BITMAPFILEHEADER) + sizeof(BITMAPINFOHEADER);
    fileHeader.bfSize = fileHeader.bfOffBits + static_cast<DWORD>(stride * height);
    BITMAPINFOHEADER header{};
    header.biSize = sizeof(BITMAPINFOHEADER);
    header.biWidth = width;
    header.biHeight = -height;
    header.biPlanes = 1;
    header.biBitCount = 32;
    header.biCompression = BI_RGB;
    FILE* file = nullptr;
    if (_wfopen_s(&file, path, L"wb") == 0 && file != nullptr) {
        fwrite(&fileHeader, sizeof(fileHeader), 1, file);
        fwrite(&header, sizeof(header), 1, file);
        fwrite(bgra.data(), 1, bgra.size(), file);
        fclose(file);
        std::printf("capture %ls (%dx%d)\n", path, width, height);
    }
}

void AddEntry(MainWindow& window, const wchar_t* path, bool directory, uint64_t size,
              bool selected) {
    SourceEntry entry;
    entry.path = path;
    entry.isDirectory = directory;
    entry.size = size;
    entry.selected = selected;
    window.m_entries.push_back(entry);
    window.m_entryItemIds.emplace_back();
    window.m_entryKeys.insert(path);
}

void ClearEntries(MainWindow& window) {
    window.m_entries.clear();
    window.m_entryItemIds.clear();
    window.m_entryKeys.clear();
    window.m_entryStates.clear();
    window.m_entryCounters.clear();
    window.m_itemStates.clear();
    window.m_selectionAnchor = -1;
    window.m_scrollOffset = 0;
    window.m_hoveredRow = -1;
    window.m_focusedRow = -1;
}

void ResetRuntimeState(MainWindow& window) {
    window.m_running = false;
    window.m_paused = false;
    window.m_currentKind = JobKind::Copy;
    window.m_engineState = EngineState::Idle;
    window.m_progress = CopyProgress{};
    window.m_displayProgress = 0.0f;
    window.m_lastElapsedSeconds = 0;
    window.m_resultText.clear();
    window.m_destinationInvalid = false;
    window.m_destinationError.clear();
    window.m_pressed = UiHit::None;
    window.m_hovered = UiHit::None;
    window.m_hoveredRow = -1;
    window.m_focused = UiHit::None;
    window.m_focusedRow = -1;
    window.m_focusVisible = false;
}

void SetDestinationForCapture(MainWindow& window, const wchar_t* destination) {
    window.m_destination = destination == nullptr ? L"" : destination;
    window.m_destinationInvalid = false;
    window.m_destinationError.clear();
    if (window.m_edit != nullptr) {
        SetWindowTextW(window.m_edit, window.m_destination.c_str());
    }
}

void AddStandardEntries(MainWindow& window, int count) {
    ClearEntries(window);
    const wchar_t* names[] = {
        L"C:\\Users\\Atszl\\Desktop\\quarterly financial report final approved version with revisions and appendices.pdf",
        L"C:\\Users\\Atszl\\Desktop\\Photos",
        L"C:\\Users\\Atszl\\Desktop\\document_2.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_3.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_4.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_5.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_6.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_7.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_8.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_9.docx",
        L"C:\\Users\\Atszl\\Desktop\\document_10.docx",
    };
    for (int index = 0; index < count && index < 11; ++index) {
        const bool directory = index == 1;
        AddEntry(window, names[index], directory, directory ? 0 : 1200000000ull, index == 0);
    }
    window.RecomputeEntryStates();
    window.m_entryStates.assign(window.m_entries.size(), ItemState::Pending);
    window.m_entryCounters.assign(window.m_entries.size(), MainWindow::EntryCounters{});
    window.m_selectionAnchor = 0;
}

void CompositeNativeEdit(const MainWindow& window, std::vector<unsigned char>& pixels,
                         int frameWidth, int frameHeight) {
    if (window.m_edit == nullptr || window.m_hwnd == nullptr ||
        GetWindowTextLengthW(window.m_edit) <= 0) {
        return;
    }
    RECT editRect{};
    RECT mainRect{};
    if (!GetWindowRect(window.m_edit, &editRect) || !GetClientRect(window.m_hwnd, &mainRect)) {
        return;
    }
    POINT clientOrigin{ 0, 0 };
    if (!ClientToScreen(window.m_hwnd, &clientOrigin)) {
        return;
    }
    const int editX = editRect.left - clientOrigin.x;
    const int editY = editRect.top - clientOrigin.y;
    const int editW = editRect.right - editRect.left;
    const int editH = editRect.bottom - editRect.top;
    if (editW <= 0 || editH <= 0) {
        return;
    }
    HDC screen = GetDC(nullptr);
    if (screen == nullptr) {
        return;
    }
    HDC mem = CreateCompatibleDC(screen);
    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = editW;
    info.bmiHeader.biHeight = -editH;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    void* bits = nullptr;
    HBITMAP bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
    if (mem == nullptr || bitmap == nullptr || bits == nullptr) {
        if (bitmap != nullptr) DeleteObject(bitmap);
        if (mem != nullptr) DeleteDC(mem);
        ReleaseDC(nullptr, screen);
        return;
    }
    HGDIOBJ old = SelectObject(mem, bitmap);
    // Child EDIT controls do not answer PrintWindow; WM_PRINTCLIENT is the supported path.
    LRESULT printed = SendMessageW(window.m_edit, WM_PRINTCLIENT, reinterpret_cast<WPARAM>(mem),
                                   PRF_CLIENT | PRF_ERASEBKGND);
    std::printf("composite edit len=%d visible=%d rect=%d,%d %dx%d printed=%ld\n",
                GetWindowTextLengthW(window.m_edit), IsWindowVisible(window.m_edit) ? 1 : 0,
                editX, editY, editW, editH, static_cast<long>(printed));
    if (printed && bits != nullptr) {
        const auto* source = static_cast<const unsigned char*>(bits);
        const int copyX = std::max(0, editX);
        const int copyY = std::max(0, editY);
        const int copyRight = std::min(frameWidth, editX + editW);
        const int copyBottom = std::min(frameHeight, editY + editH);
        const int copyWidth = copyRight - copyX;
        for (int y = copyY; y < copyBottom; ++y) {
            const int sourceY = y - editY;
            const unsigned char* sourceRow = source + static_cast<size_t>(sourceY) * editW * 4;
            unsigned char* targetRow =
                pixels.data() + (static_cast<size_t>(y) * frameWidth + copyX) * 4;
            const int sourceX = copyX - editX;
            std::memcpy(targetRow, sourceRow + static_cast<size_t>(sourceX) * 4,
                        static_cast<size_t>(copyWidth) * 4);
            for (int x = 0; x < copyWidth; ++x) {
                targetRow[x * 4 + 3] = 255;
            }
        }
    }
    SelectObject(mem, old);
    DeleteObject(bitmap);
    DeleteDC(mem);
    ReleaseDC(nullptr, screen);
}

bool MenuGrayed(HWND hwnd, UINT command) {
    HMENU menu = GetMenu(hwnd);
    if (menu == nullptr) {
        return false;
    }
    const UINT state = GetMenuState(menu, command, MF_BYCOMMAND);
    return (state & (MF_GRAYED | MF_DISABLED)) != 0;
}

std::wstring MenuItemText(HMENU menu, int index) {
    wchar_t buffer[128]{};
    GetMenuStringW(menu, static_cast<UINT>(index), buffer, 128, MF_BYPOSITION);
    return std::wstring(buffer);
}

void CheckRegular1120(MainWindow& window) {
    const Layout& l = window.m_layout;
    ExpectRect("commandRow", l.commandRow, 24, 16, 1096, 60);
    ExpectRect("addFiles", l.addFiles, 24, 22, 152, 54);
    ExpectRect("addFolder", l.addFolder, 160, 22, 288, 54);
    ExpectRect("remove", l.removeButton, 296, 22, 392, 54);
    ExpectRect("clear", l.clearButton, 400, 22, 480, 54);
    ExpectRect("sourceRow", l.sourceRow, 24, 68, 1096, 124);
    ExpectRect("sourceLabel", l.sourceLabel, 24, 68, 120, 124);
    ExpectRect("sourceField", l.sourceField, 132, 68, 1096, 124);
    ExpectRect("destinationLabel", l.destinationLabel, 24, 128, 120, 168);
    ExpectRect("destinationField", l.destinationField, 132, 128, 992, 168);
    ExpectRect("browse", l.browseButton, 1000, 128, 1096, 168);
    ExpectRect("listFrame", l.listFrame, 24, 176, 752, 632);
    ExpectRect("listHeader", l.listHeader, 24, 176, 752, 212);
    ExpectRect("listBody", l.listBody, 24, 212, 752, 632);
    ExpectRect("listHeaderName", l.listHeaderName, 36, 176, 400, 212);
    ExpectRect("listHeaderSize", l.listHeaderSize, 412, 176, 500, 212);
    ExpectRect("listHeaderState", l.listHeaderState, 512, 176, 608, 212);
    ExpectRect("listHeaderProgress", l.listHeaderProgress, 620, 176, 740, 212);
    ExpectRect("optionsRail", l.optionsRail, 776, 176, 1096, 632);
    ExpectRect("railTransfer", l.railTransfer, 776, 176, 1096, 304);
    ExpectRect("railMode", l.railMode, 784, 204, 984, 236);
    ExpectRect("railPolicy", l.railPolicy, 784, 264, 1088, 296);
    ExpectRect("railOptions", l.railOptions, 776, 312, 1096, 416);
    ExpectRect("railVerify", l.railVerify, 784, 340, 932, 372);
    ExpectRect("railTimestamps", l.railTimestamps, 940, 340, 1088, 372);
    ExpectRect("railAttributes", l.railAttributes, 784, 376, 932, 408);
    ExpectRect("railAcl", l.railAcl, 940, 376, 1088, 408);
    ExpectRect("railPerformance", l.railPerformance, 776, 424, 1096, 492);
    ExpectRect("railWorkers", l.railWorkers, 784, 452, 912, 484);
    ExpectRect("railWorkersMinus", l.railWorkersMinus, 784, 452, 816, 484);
    ExpectRect("railWorkersValue", l.railWorkersValue, 816, 452, 880, 484);
    ExpectRect("railWorkersPlus", l.railWorkersPlus, 880, 452, 912, 484);
    ExpectRect("actionStrip", l.actionStrip, 0, 640, 1120, 744);
    ExpectRect("progressTrack", l.progressTrack, 24, 660, 716, 668);
    ExpectRect("progressPercent", l.progressPercent, 728, 654, 772, 670);
    ExpectRect("stateText", l.stateText, 24, 676, 772, 700);
    ExpectRect("detailText", l.detailText, 24, 702, 772, 720);
    ExpectRect("actionCopy", l.actionCopy, 844, 674, 976, 710);
    ExpectRect("actionMove", l.actionMove, 984, 674, 1096, 710);
    ExpectRect("actionPause", l.actionPause, 880, 674, 992, 710);
    ExpectRect("actionCancel", l.actionCancel, 1000, 674, 1096, 710);
    ExpectRect("emptyTitle", l.emptyTitle, 208, 342, 568, 370);
    ExpectRect("emptyBody", l.emptyBody, 208, 374, 568, 418);
    ExpectRect("emptyAddFiles", l.emptyAddFiles, 252, 426, 380, 458);
    ExpectRect("emptyAddFolder", l.emptyAddFolder, 396, 426, 524, 458);
    ExpectInt("visibleRows", l.visibleRows, 13);
    ExpectInt("rowHeight", static_cast<long long>(l.rowHeight), 32);
    ExpectTrue("compact=false", !l.compact);
    ExpectTrue("tight=false", !l.tight);
}

void CheckRegular880(MainWindow& window) {
    const Layout& l = window.m_layout;
    ExpectRect("880.commandRow", l.commandRow, 24, 16, 856, 60);
    ExpectRect("880.addFolder", l.addFolder, 160, 22, 288, 54);
    ExpectRect("880.sourceField", l.sourceField, 132, 68, 856, 124);
    ExpectRect("880.destinationField", l.destinationField, 132, 128, 752, 168);
    ExpectRect("880.browse", l.browseButton, 760, 128, 856, 168);
    ExpectRect("880.listFrame", l.listFrame, 24, 176, 544, 492);
    ExpectRect("880.listHeaderName", l.listHeaderName, 36, 176, 260, 212);
    ExpectRect("880.listHeaderSize", l.listHeaderSize, 268, 176, 340, 212);
    ExpectRect("880.listHeaderState", l.listHeaderState, 348, 176, 428, 212);
    ExpectRect("880.listHeaderProgress", l.listHeaderProgress, 436, 176, 532, 212);
    ExpectRect("880.optionsRail", l.optionsRail, 568, 176, 856, 492);
    ExpectRect("880.railTransfer", l.railTransfer, 568, 176, 856, 304);
    ExpectRect("880.railMode", l.railMode, 576, 204, 776, 236);
    ExpectRect("880.railPolicy", l.railPolicy, 576, 264, 848, 296);
    ExpectRect("880.railVerify", l.railVerify, 576, 340, 708, 372);
    ExpectRect("880.railTimestamps", l.railTimestamps, 716, 340, 848, 372);
    ExpectRect("880.railPerformance", l.railPerformance, 568, 424, 856, 492);
    ExpectRect("880.railWorkers", l.railWorkers, 576, 452, 704, 484);
    ExpectRect("880.actionStrip", l.actionStrip, 0, 500, 880, 604);
    ExpectRect("880.progressTrack", l.progressTrack, 24, 520, 476, 528);
    ExpectRect("880.progressPercent", l.progressPercent, 488, 514, 532, 530);
    ExpectRect("880.stateText", l.stateText, 24, 536, 532, 560);
    ExpectRect("880.detailText", l.detailText, 24, 562, 532, 580);
    ExpectRect("880.actionCopy", l.actionCopy, 604, 534, 736, 570);
    ExpectRect("880.actionMove", l.actionMove, 744, 534, 856, 570);
    ExpectRect("880.actionPause", l.actionPause, 640, 534, 752, 570);
    ExpectRect("880.actionCancel", l.actionCancel, 760, 534, 856, 570);
    ExpectInt("880.visibleRows", l.visibleRows, 8);
    ExpectTrue("880.compact=false", !l.compact);
}

void CheckCompact720(MainWindow& window) {
    const Layout& l = window.m_layout;
    ExpectRect("720.commandRow", l.commandRow, 12, 8, 708, 48);
    ExpectRect("720.addFiles", l.addFiles, 12, 12, 124, 44);
    ExpectRect("720.addFolder", l.addFolder, 132, 12, 244, 44);
    ExpectRect("720.remove", l.removeButton, 252, 12, 332, 44);
    ExpectRect("720.clear", l.clearButton, 340, 12, 404, 44);
    ExpectRect("720.sourceRow", l.sourceRow, 12, 56, 708, 100);
    ExpectRect("720.sourceLabel", l.sourceLabel, 12, 56, 108, 100);
    ExpectRect("720.sourceField", l.sourceField, 120, 56, 708, 100);
    ExpectRect("720.destinationLabel", l.destinationLabel, 12, 104, 108, 140);
    ExpectRect("720.destinationField", l.destinationField, 120, 104, 604, 140);
    ExpectRect("720.browse", l.browseButton, 612, 104, 708, 140);
    ExpectRect("720.listFrame", l.listFrame, 12, 148, 460, 346);
    ExpectRect("720.listHeader", l.listHeader, 12, 148, 460, 180);
    ExpectRect("720.listBody", l.listBody, 12, 180, 460, 346);
    ExpectRect("720.optionsRail", l.optionsRail, 472, 148, 708, 346);
    ExpectRect("720.railTransfer", l.railTransfer, 472, 148, 708, 276);
    ExpectRect("720.railMode", l.railMode, 480, 176, 680, 208);
    ExpectRect("720.railPolicy", l.railPolicy, 480, 236, 700, 268);
    ExpectRect("720.railOptions", l.railOptions, 472, 284, 708, 388);
    ExpectRect("720.railVerify", l.railVerify, 480, 312, 586, 344);
    ExpectRect("720.railTimestamps", l.railTimestamps, 594, 312, 700, 344);
    ExpectRect("720.railAttributes", l.railAttributes, 480, 348, 586, 380);
    ExpectRect("720.railAcl", l.railAcl, 594, 348, 700, 380);
    ExpectRect("720.railPerformance", l.railPerformance, 472, 396, 708, 464);
    ExpectRect("720.railWorkers", l.railWorkers, 480, 424, 608, 456);
    ExpectRect("720.emptyTitle", l.emptyTitle, 56, 204, 416, 232);
    ExpectRect("720.emptyBody", l.emptyBody, 56, 236, 416, 280);
    ExpectRect("720.emptyAddFiles", l.emptyAddFiles, 100, 288, 228, 320);
    ExpectRect("720.emptyAddFolder", l.emptyAddFolder, 244, 288, 372, 320);
    ExpectRect("720.actionStrip", l.actionStrip, 0, 354, 720, 442);
    ExpectRect("720.progressTrack", l.progressTrack, 12, 368, 408, 374);
    ExpectRect("720.progressPercent", l.progressPercent, 420, 362, 464, 378);
    ExpectRect("720.stateText", l.stateText, 12, 378, 464, 398);
    ExpectRect("720.detailText", l.detailText, 12, 400, 464, 416);
    ExpectRect("720.actionCopy", l.actionCopy, 500, 382, 604, 414);
    ExpectRect("720.actionMove", l.actionMove, 612, 382, 708, 414);
    ExpectRect("720.actionPause", l.actionPause, 524, 382, 620, 414);
    ExpectRect("720.actionCancel", l.actionCancel, 628, 382, 708, 414);
    ExpectTrue("720.compact=true", l.compact);
    ExpectTrue("720.tight=false", !l.tight);
}

void CheckTight640(MainWindow& window) {
    const Layout& l = window.m_layout;
    ExpectRect("640.listFrame", l.listFrame, 12, 148, 380, 256);
    ExpectRect("640.listHeader", l.listHeader, 12, 148, 380, 180);
    ExpectRect("640.listBody", l.listBody, 12, 180, 380, 256);
    ExpectRect("640.optionsRail", l.optionsRail, 392, 148, 628, 256);
    ExpectRect("640.actionStrip", l.actionStrip, 0, 264, 640, 352);
    ExpectRect("640.progressTrack", l.progressTrack, 12, 278, 328, 284);
    ExpectRect("640.stateText", l.stateText, 12, 288, 384, 308);
    ExpectRect("640.detailText", l.detailText, 12, 310, 384, 326);
    ExpectRect("640.actionCopy", l.actionCopy, 420, 292, 524, 324);
    ExpectRect("640.actionMove", l.actionMove, 532, 292, 628, 324);
    ExpectRect("640.listHeaderName", l.listHeaderName, 24, 148, 148, 180);
    ExpectRect("640.listHeaderSize", l.listHeaderSize, 152, 148, 216, 180);
    ExpectRect("640.listHeaderState", l.listHeaderState, 220, 148, 292, 180);
    ExpectRect("640.listHeaderProgress", l.listHeaderProgress, 296, 148, 368, 180);
    ExpectInt("640.visibleRows", l.visibleRows, 2);
    ExpectTrue("640.tight=true", l.tight);
}

} // namespace

int main() {
    setvbuf(stdout, nullptr, _IONBF, 0);
    printf("harness start\n");
    INITCOMMONCONTROLSEX commonControls{};
    commonControls.dwSize = sizeof(commonControls);
    commonControls.dwICC = ICC_STANDARD_CLASSES;
    InitCommonControlsEx(&commonControls);
    CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    MainWindow window;
    printf("mainwindow constructed\n");
    if (!window.Create(GetModuleHandleW(nullptr), SW_HIDE)) {
        std::printf("MainWindow::Create failed\n");
        return 2;
    }
    HWND hwnd = window.Hwnd();
    std::printf("window created %p\n", static_cast<void*>(hwnd));

    // ---- Native menu structure (contract 3.1) ----
    HMENU menu = GetMenu(hwnd);
    ExpectTrue("menu exists", menu != nullptr);
    if (menu != nullptr) {
        ExpectInt("menu top-level count", GetMenuItemCount(menu), 3);
        const wchar_t* expectedPops[] = { L"&File", L"&Tools", L"&Help" };
        for (int index = 0; index < 3; ++index) {
            const std::wstring label = MenuItemText(menu, index);
            if (label.find(expectedPops[index]) == std::wstring::npos) {
                std::printf("FAIL menu popup %d label='%ls'\n", index, label.c_str());
                ++g_failures;
            }
        }
        HMENU fileMenu = GetSubMenu(menu, 0);
        HMENU toolsMenu = GetSubMenu(menu, 1);
        HMENU helpMenu = GetSubMenu(menu, 2);
        ExpectTrue("file submenu", fileMenu != nullptr);
        ExpectTrue("tools submenu", toolsMenu != nullptr);
        ExpectTrue("help submenu", helpMenu != nullptr);
        if (fileMenu != nullptr) {
            const UINT expectedFile[] = { 40001, 40002, 0, 40003, 40004, 0, 40005 };
            const int expectedCount = static_cast<int>(sizeof(expectedFile) / sizeof(UINT));
            ExpectInt("file item count", GetMenuItemCount(fileMenu), expectedCount);
            for (int index = 0; index < expectedCount; ++index) {
                const UINT id = GetMenuItemID(fileMenu, static_cast<UINT>(index));
                if (id != expectedFile[index]) {
                    std::printf("FAIL file menu id[%d]=%u want %u\n", index, id,
                                expectedFile[index]);
                    ++g_failures;
                }
            }
            std::printf("File: 'Add Files...:%u' 'Add Folder...:%u' 'Remove:%u' 'Clear:%u' 'Exit:%u'\n",
                        GetMenuItemID(fileMenu, 0), GetMenuItemID(fileMenu, 1),
                        GetMenuItemID(fileMenu, 3), GetMenuItemID(fileMenu, 4),
                        GetMenuItemID(fileMenu, 6));
        }
        if (toolsMenu != nullptr) {
            ExpectInt("tools item count", GetMenuItemCount(toolsMenu), 4);
            ExpectInt("tools.settings", GetMenuItemID(toolsMenu, 0), 40101);
            ExpectInt("tools.install", GetMenuItemID(toolsMenu, 2), 40102);
            ExpectInt("tools.remove", GetMenuItemID(toolsMenu, 3), 40103);
        }
        if (helpMenu != nullptr) {
            ExpectInt("help item count", GetMenuItemCount(helpMenu), 3);
            ExpectInt("help.updates", GetMenuItemID(helpMenu, 0), 40201);
            ExpectInt("help.about", GetMenuItemID(helpMenu, 2), 40202);
        }
    }

    // ---- Exact layout at the two acceptance sizes and at compact/tight ----
    ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
    CheckRegular1120(window);
    std::printf("1120x760 dpi=%u layout ok (renderer dpi=%u)\n", window.m_dpi,
                window.m_renderer.Dpi());

    ApplySize(window, hwnd, 96, 880.0f, 620.0f);
    CheckRegular880(window);
    std::printf("880x620 layout ok\n");

    // The work area here is 1440x900 px; at the monitor's 192 DPI that is 720x450 DIP, so the
    // work-area-aware minimum is 640x400 DIP and the compact/tight windows are legal (4.5).
    ApplySize(window, hwnd, 192, 720.0f, 450.0f);
    CheckCompact720(window);
    std::printf("720x450 compact layout ok at 200%% (renderer dpi=%u)\n", window.m_renderer.Dpi());

    ApplySize(window, hwnd, 192, 640.0f, 360.0f);
    CheckTight640(window);
    std::printf("640x360 tight layout ok at 200%%\n");

    // WM_GETMINMAXINFO at 200%: 880x620 DIP when the work area allows it, otherwise the 4.5
    // work-area-aware minimum. The expected client size is derived from the real work area.
    window.m_dpi = 192;
    MINMAXINFO compactMinmax{};
    SendMessageW(hwnd, WM_GETMINMAXINFO, 0, reinterpret_cast<LPARAM>(&compactMinmax));
    RECT workArea{};
    MONITORINFO monitorInfo{};
    monitorInfo.cbSize = sizeof(monitorInfo);
    GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &monitorInfo);
    workArea = monitorInfo.rcWork;
    const float workWidthDip = static_cast<float>(workArea.right - workArea.left) / 2.0f;
    const float workHeightDip = static_cast<float>(workArea.bottom - workArea.top) / 2.0f;
    const float minClientDipW =
        workWidthDip < 880.0f ? std::min(workWidthDip, std::max(640.0f, workWidthDip - 80.0f))
                              : 880.0f;
    const float minClientDipH =
        workHeightDip < 620.0f ? std::min(workHeightDip, std::max(400.0f, workHeightDip - 80.0f))
                               : 620.0f;
    RECT compactExpected{ 0, 0, static_cast<LONG>(std::lround(minClientDipW * 2.0f)),
                          static_cast<LONG>(std::lround(minClientDipH * 2.0f)) };
    AdjustWindowRectEx(&compactExpected, static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE)),
                       TRUE, static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE)));
    ExpectInt("compact minmax.x", compactMinmax.ptMinTrackSize.x,
              compactExpected.right - compactExpected.left);
    ExpectInt("compact minmax.y", compactMinmax.ptMinTrackSize.y,
              compactExpected.bottom - compactExpected.top);
    std::printf("compact minmax %ldx%ld (work area %.0fx%.0f DIP, min client %.0fx%.0f DIP)\n",
                compactMinmax.ptMinTrackSize.x, compactMinmax.ptMinTrackSize.y, workWidthDip,
                workHeightDip, minClientDipW, minClientDipH);

    ApplySize(window, hwnd, 144, 1120.0f, 760.0f);
    CheckRegular1120(window);
    ExpectInt("144dpi renderer", window.m_renderer.Dpi(), 144);
    std::printf("1120x760 at 150%% layout ok (renderer dpi=%u)\n", window.m_renderer.Dpi());

    // WM_DPICHANGED path at 125% and 150%: suggested window rect in pixels, one effective DPI
    // for layout, renderer and the native EDIT.
    const auto dpichanged = [&window, hwnd](UINT dpi) {
        const float scale = static_cast<float>(dpi) / 96.0f;
        RECT windowRect{ 0, 0, static_cast<LONG>(std::lround(1120.0f * scale)),
                         static_cast<LONG>(std::lround(760.0f * scale)) };
        AdjustWindowRectEx(&windowRect, static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE)), TRUE,
                           static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE)));
        window.OnDpiChanged(dpi, windowRect);
    };

    ApplySize(window, hwnd, 96, 1000.0f, 700.0f);
    dpichanged(120);
    CheckRegular1120(window);
    ExpectInt("120dpi renderer", window.m_renderer.Dpi(), 120);
    {
        RECT editRect{};
        GetWindowRect(window.m_edit, &editRect);
        POINT origin{ 0, 0 };
        ClientToScreen(hwnd, &origin);
        const int expectedLeft = 132 + 2;
        const int expectedTop = 128 + 2;
        const int expectedWidth = (992 - 132) - 4;
        const int expectedHeight = 40 - 4;
        const int scale = 120;
        const auto px = [scale](int dip) { return MulDiv(dip, scale, 96); };
        ExpectTrue("120 EDIT left",
                   std::abs((editRect.left - origin.x) - px(expectedLeft)) <= 1);
        ExpectTrue("120 EDIT top",
                   std::abs((editRect.top - origin.y) - px(expectedTop)) <= 1);
        ExpectTrue("120 EDIT width",
                   std::abs((editRect.right - editRect.left) - px(expectedWidth)) <= 1);
        ExpectTrue("120 EDIT height",
                   std::abs((editRect.bottom - editRect.top) - px(expectedHeight)) <= 1);
    }
    std::printf("1120x760 at 125%% via WM_DPICHANGED ok (renderer dpi=%u)\n",
                window.m_renderer.Dpi());

    ApplySize(window, hwnd, 96, 1000.0f, 700.0f);
    dpichanged(192);
    CheckRegular1120(window);
    ExpectInt("192dpi renderer", window.m_renderer.Dpi(), 192);
    std::printf("1120x760 at 200%% via WM_DPICHANGED ok (renderer dpi=%u)\n",
                window.m_renderer.Dpi());

    // ---- WM_GETMINMAXINFO: 880x620 DIP client minimum including frame+menu ----
    window.m_dpi = 96;
    MINMAXINFO minmax{};
    SendMessageW(hwnd, WM_GETMINMAXINFO, 0, reinterpret_cast<LPARAM>(&minmax));
    RECT expected{ 0, 0, 880, 620 };
    AdjustWindowRectEx(&expected, static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE)), TRUE,
                       static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE)));
    ExpectInt("minmax.x", minmax.ptMinTrackSize.x, expected.right - expected.left);
    ExpectInt("minmax.y", minmax.ptMinTrackSize.y, expected.bottom - expected.top);
    std::printf("minmax %ldx%ld (expected %ldx%ld)\n", minmax.ptMinTrackSize.x,
                minmax.ptMinTrackSize.y, expected.right - expected.left,
                expected.bottom - expected.top);

    // ---- Hit-testing: enabled/hidden actions, rail controls, list rows ----
    ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
    window.m_entries.clear();
    window.m_entryItemIds.clear();
    window.m_entryKeys.clear();
    AddEntry(window, L"C:\\test\\alpha.txt", false, 1200, true);
    AddEntry(window, L"C:\\test\\folder", true, 0, false);
    window.m_destination = L"C:\\test\\out";
    window.m_running = false;
    window.m_paused = false;
    window.ComputeLayout();

    const auto hitAt = [&window](float x, float y) {
        return window.HitTest(DipPoint(96, x, y));
    };
    ExpectInt("hit addFiles", static_cast<int>(hitAt(30, 30).hit),
              static_cast<int>(UiHit::AddFiles));
    ExpectInt("hit remove", static_cast<int>(hitAt(300, 30).hit),
              static_cast<int>(UiHit::Remove));
    ExpectInt("hit clear", static_cast<int>(hitAt(410, 30).hit), static_cast<int>(UiHit::Clear));
    ExpectInt("hit browse", static_cast<int>(hitAt(1005, 140).hit),
              static_cast<int>(UiHit::Browse));
    ExpectInt("hit source", static_cast<int>(hitAt(200, 90).hit),
              static_cast<int>(UiHit::SourceField));
    ExpectInt("hit destination", static_cast<int>(hitAt(300, 140).hit),
              static_cast<int>(UiHit::DestinationField));
    ExpectInt("hit mode copy", static_cast<int>(hitAt(820, 215).hit),
              static_cast<int>(UiHit::RailModeCopy));
    ExpectInt("hit mode move", static_cast<int>(hitAt(950, 215).hit),
              static_cast<int>(UiHit::RailModeMove));
    ExpectInt("hit policy skip", static_cast<int>(hitAt(920, 280).hit),
              static_cast<int>(UiHit::RailPolicySkip));
    ExpectInt("hit verify", static_cast<int>(hitAt(800, 355).hit),
              static_cast<int>(UiHit::RailVerify));
    ExpectInt("hit workers minus", static_cast<int>(hitAt(790, 460).hit),
              static_cast<int>(UiHit::RailWorkersMinus));
    ExpectInt("hit workers plus", static_cast<int>(hitAt(900, 460).hit),
              static_cast<int>(UiHit::RailWorkersPlus));
    ExpectInt("hit copy action", static_cast<int>(hitAt(900, 690).hit),
              static_cast<int>(UiHit::Copy));
    ExpectInt("hit list row1", static_cast<int>(hitAt(100, 220).hit),
              static_cast<int>(UiHit::List));
    ExpectInt("hit list row index", hitAt(100, 220).row, 0);
    ExpectInt("hit list header none", static_cast<int>(hitAt(100, 185).hit),
              static_cast<int>(UiHit::None));
    ExpectInt("hit empty area none", static_cast<int>(hitAt(400, 760 - 4).hit),
              static_cast<int>(UiHit::None));

    // Menu enable states track selection/list/running.
    window.UpdateMenuState();
    ExpectTrue("menu remove enabled", !MenuGrayed(hwnd, 40003));
    ExpectTrue("menu clear enabled", !MenuGrayed(hwnd, 40004));
    ExpectTrue("menu add enabled", !MenuGrayed(hwnd, 40001));

    window.m_running = true;
    window.m_paused = false;
    window.UpdateMenuState();
    window.ComputeLayout();
    ExpectTrue("menu add grayed while running", MenuGrayed(hwnd, 40001));
    ExpectTrue("menu remove grayed while running", MenuGrayed(hwnd, 40003));
    ExpectTrue("menu clear grayed while running", MenuGrayed(hwnd, 40004));
    // Copy occupies 844..976 and Pause 880..992 (alternative states, never both hit):
    // x=860 is inside Copy but outside Pause/Cancel; x=995 is inside Move (984..1096) but
    // outside Pause (..992) and Cancel (1000..).
    ExpectInt("hidden copy not hittable", static_cast<int>(hitAt(860, 690).hit),
              static_cast<int>(UiHit::None));
    ExpectInt("hidden move not hittable", static_cast<int>(hitAt(995, 690).hit),
              static_cast<int>(UiHit::None));
    ExpectInt("pause hit", static_cast<int>(hitAt(930, 690).hit),
              static_cast<int>(UiHit::Pause));
    ExpectInt("cancel hit", static_cast<int>(hitAt(1050, 690).hit),
              static_cast<int>(UiHit::Cancel));
    ExpectInt("rail disabled not hittable", static_cast<int>(hitAt(800, 355).hit),
              static_cast<int>(UiHit::None));
    ExpectInt("add disabled not hittable", static_cast<int>(hitAt(30, 30).hit),
              static_cast<int>(UiHit::None));

    window.m_paused = true;
    window.ComputeLayout();
    ExpectInt("resume hit", static_cast<int>(hitAt(930, 690).hit),
              static_cast<int>(UiHit::Resume));

    // ---- Focus order: idle vs running ----
    window.m_running = false;
    window.m_paused = false;
    window.ComputeLayout();
    UiHit focusOrder[24]{};
    int focusCount = window.BuildFocusOrder(focusOrder, 24);
    ExpectTrue("focus order idle > 10", focusCount > 10);
    bool hasCopy = false;
    for (int index = 0; index < focusCount; ++index) {
        if (focusOrder[index] == UiHit::Copy) hasCopy = true;
    }
    ExpectTrue("focus order has copy", hasCopy);
    window.m_running = true;
    window.ComputeLayout();
    focusCount = window.BuildFocusOrder(focusOrder, 24);
    bool hasRail = false;
    bool hasPause = false;
    for (int index = 0; index < focusCount; ++index) {
        if (focusOrder[index] == UiHit::RailVerify) hasRail = true;
        if (focusOrder[index] == UiHit::Pause) hasPause = true;
    }
    ExpectTrue("running focus has pause", hasPause);
    ExpectTrue("running focus no rail", !hasRail);
    window.m_running = false;
    window.ComputeLayout();

    // ---- UiModel population ----
    UiModel model;
    window.m_highContrast = false;
    window.m_reducedMotion = true;
    window.BuildUiModel(model);
    ExpectTrue("model theme light", model.theme == ThemeMode::Light);
    ExpectTrue("model reducedMotion", model.reducedMotion);
    ExpectTrue("model highContrast", !model.highContrast);
    ExpectTrue("model canStart", model.canStart);
    ExpectTrue("model focus visible field exists", model.focused == window.m_focused);
    ExpectTrue("model selection summary non-empty", !model.selectionSummary.empty());
    ExpectTrue("model source summary", model.sourceSummary.find(L"2 items") != std::wstring::npos);
    ExpectTrue("model empty body", model.emptyBody.find(L"Add files") != std::wstring::npos);
    ExpectTrue("model progress detail", !model.progressDetail.empty());
    std::printf("model: state='%ls' detail='%ls' summary='%ls'\n", model.stateText.c_str(),
                model.progressDetail.c_str(), model.selectionSummary.c_str());

    // Invalid destination: red field + inline validation line, no layout shift (contract 3.4).
    window.m_destinationInvalid = true;
    window.m_destinationError = L"The destination is a file, not a folder.";
    window.BuildUiModel(model);
    ExpectTrue("invalid destination model", !model.destinationValid);
    ExpectTrue("invalid destination detail", model.progressDetail == window.m_destinationError);
    window.m_destinationInvalid = false;
    window.m_destinationError.clear();

    // ---- Keyboard focus movement, Space/arrow activation, Delete (contract 5.3) ----
    window.m_running = false;
    window.m_paused = false;
    window.m_focused = UiHit::AddFiles;
    window.MoveFocus(true);
    ExpectInt("tab addFiles->addFolder", static_cast<int>(window.m_focused),
              static_cast<int>(UiHit::AddFolder));

    window.FocusHit(UiHit::RailVerify);
    const bool verifyBefore = window.m_options.verify;
    window.OnKeyDown(VK_SPACE);
    ExpectTrue("space toggles verify", window.m_options.verify != verifyBefore);

    window.FocusHit(UiHit::RailWorkersPlus);
    const int workersBefore = window.m_workerSetting;
    window.OnKeyDown(VK_UP);
    ExpectInt("up increments workers", window.m_workerSetting,
              std::min(workersBefore + 1, 32));
    window.OnKeyDown(VK_HOME);
    ExpectInt("home resets workers", window.m_workerSetting, 0);

    window.FocusHit(UiHit::RailPolicyOverwrite);
    window.m_policyIndex = 0;
    window.OnKeyDown(VK_RIGHT);
    ExpectInt("right advances policy", window.m_policyIndex, 1);

    window.FocusHit(UiHit::RailModeCopy);
    window.m_modeIndex = 0;
    window.OnKeyDown(VK_RIGHT);
    ExpectInt("right selects move mode", window.m_modeIndex, 1);
    window.OnKeyDown(VK_LEFT);
    ExpectInt("left selects copy mode", window.m_modeIndex, 0);

    // Eight rows fill the body; the hidden empty-state buttons must not steal row hits.
    window.m_entries.clear();
    window.m_entryItemIds.clear();
    window.m_entryKeys.clear();
    window.m_entryStates.clear();
    window.m_entryCounters.clear();
    for (int index = 0; index < 8; ++index) {
        const std::wstring path =
            L"C:\\test\\row_" + std::to_wstring(index) + L".bin";
        AddEntry(window, path.c_str(), false, 4096, index == 0);
    }
    window.RecomputeEntryStates();
    window.ComputeLayout();
    const HitResult rowHit = window.HitTest(DipPoint(96, 300, 440));
    ExpectInt("row hit not empty button", static_cast<int>(rowHit.hit),
              static_cast<int>(UiHit::List));
    ExpectInt("row index under empty-button rect", rowHit.row, 7);

    window.m_running = true;
    {
        BYTE keyboard[256]{};
        GetKeyboardState(keyboard);
        keyboard[VK_CONTROL] |= 0x80;
        SetKeyboardState(keyboard);
        ExpectTrue("ctrl+o handled while running", window.HandleShortcut(L'O'));
        keyboard[VK_CONTROL] = 0;
        SetKeyboardState(keyboard);
    }
    window.m_running = false;

    window.m_focused = UiHit::List;
    window.m_focusedRow = 0;
    window.OnKeyDown(VK_DELETE);
    ExpectInt("delete removes selected row", static_cast<long long>(window.m_entries.size()), 7);

    // Empty-state buttons become real hit targets and focus stops only when the list is empty.
    window.m_entries.clear();
    window.m_entryItemIds.clear();
    window.m_entryKeys.clear();
    window.m_entryStates.clear();
    window.m_entryCounters.clear();
    window.ComputeLayout();
    const HitResult emptyHit = window.HitTest(DipPoint(96, 316, 442));
    ExpectInt("empty add files hit", static_cast<int>(emptyHit.hit),
              static_cast<int>(UiHit::EmptyAddFiles));
    UiHit emptyOrder[24]{};
    const int emptyFocusCount = window.BuildFocusOrder(emptyOrder, 24);
    bool hasEmptyButton = false;
    for (int index = 0; index < emptyFocusCount; ++index) {
        if (emptyOrder[index] == UiHit::EmptyAddFiles) hasEmptyButton = true;
    }
    ExpectTrue("empty button focusable", hasEmptyButton);

    // ---- SelectRow keeps menu state in sync ----
    window.m_entries.clear();
    window.m_entryItemIds.clear();
    window.m_entryKeys.clear();
    window.m_entryStates.clear();
    window.m_entryCounters.clear();
    AddEntry(window, L"C:\\test\\alpha.txt", false, 1200, false);
    AddEntry(window, L"C:\\test\\beta.txt", false, 2400, false);
    window.RecomputeEntryStates();
    window.m_destination = L"C:\\test\\out";
    window.ComputeLayout();
    window.SelectRow(1, false, false);
    ExpectTrue("selection changed", window.m_entries[1].selected);
    window.m_options.verify = false;
    window.m_workerSetting = 0;

    // ---- t10 / DR-4: reduced-motion harness evidence (SPI_GETCLIENTAREAANIMATION) ----
    {
        BOOL originalAnimation = TRUE;
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &originalAnimation, 0);
        const bool originalReducedMotion = originalAnimation == FALSE;
        const auto setAnimation = [](BOOL value) {
            return SystemParametersInfoW(
                       SPI_SETCLIENTAREAANIMATION, 0,
                       reinterpret_cast<void*>(static_cast<INT_PTR>(value)), 0) != FALSE;
        };
        ExpectTrue("reduced-motion setting readable", setAnimation(TRUE));
        window.RefreshAccessibilitySettings();
        ExpectTrue("motion enabled by default", !window.m_reducedMotion);
        window.m_running = true;
        window.m_progress = CopyProgress{};
        window.m_progress.totalBytes = 100;
        window.m_progress.completedBytes = 50;
        window.m_displayProgress = 0.0f;
        window.StartMotion(150);
        ExpectTrue("motion timer active while animation enabled", window.m_motionActive);
        ExpectTrue("animation setting can be disabled", setAnimation(FALSE));
        window.RefreshAccessibilitySettings();
        ExpectTrue("reduced motion read after toggle", window.m_reducedMotion);
        ExpectTrue("motion timer killed", !window.m_motionActive);
        ExpectFloat("progress snapped to target", window.m_displayProgress, 0.5);
        window.m_displayProgress = 0.0f;
        window.StartMotion(150);
        ExpectTrue("no motion timer under reduced motion", !window.m_motionActive);
        ExpectFloat("start motion snaps", window.m_displayProgress, 0.5);
        std::printf("reduced motion: active=%d snapped=%.2f\n", window.m_motionActive ? 1 : 0,
                    window.m_displayProgress);
        const BOOL restored = setAnimation(originalAnimation);
        window.RefreshAccessibilitySettings();
        ExpectTrue("animation setting restored exactly",
                   restored != FALSE && window.m_reducedMotion == originalReducedMotion);
        std::printf("reduced motion original=%d current=%d\n", originalReducedMotion ? 1 : 0,
                    window.m_reducedMotion ? 1 : 0);
        window.m_running = false;
        window.m_progress = CopyProgress{};
        window.m_displayProgress = 0.0f;
    }

    // ---- Offscreen visual captures of the real MainWindow layout + UiModel (contract 3-4) ----
    Renderer captureRenderer;
    if (!captureRenderer.Initialize()) {
        std::printf("FAIL capture renderer init\n");
        ++g_failures;
    } else {
        // ---- Coherent state-model captures (t10 / DR-3) -------------------------------------
        // Every capture below is built from a fresh, internally consistent model. Destination
        // text is the real native EDIT child composited at its actual rect because the offscreen
        // D2D capture cannot paint HWND children; all other pixels are real Renderer output.
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        UpdateWindow(hwnd);

        const auto capture = [&window, &captureRenderer](const wchar_t* name, UINT dpi,
                                                         int width, int height) {
            UiModel frameModel;
            window.BuildUiModel(frameModel);
            std::vector<unsigned char> pixels;
            const HRESULT hr = RenderFrameToDib(captureRenderer, window.m_layout, frameModel,
                                                window, dpi, width, height, pixels);
            if (FAILED(hr)) {
                std::printf("FAIL capture %ls hr=0x%08lX\n", name,
                            static_cast<unsigned long>(hr));
                ++g_failures;
                return;
            }
            CompositeNativeEdit(window, pixels, width, height);
            SaveBmp(name, width, height, pixels);
        };

        const std::wstring base = L"C:\\Users\\Atszl\\AppData\\Local\\Temp\\scui_layout\\";
        const wchar_t* validDestination = L"C:\\Users\\Atszl\\Desktop\\out";
        window.m_policyIndex = 0;
        window.m_modeIndex = 0;
        window.m_options.verify = false;
        window.m_options.preserveTimestamps = true;
        window.m_options.preserveAttributes = true;
        window.m_options.preserveAcl = false;
        window.m_workerSetting = 0;

        // A1: empty, Ready + "No items", disabled Copy/Move.
        ClearEntries(window);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, L"");
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::None;
        window.m_focusVisible = false;
        {
            UiModel emptyModel;
            window.BuildUiModel(emptyModel);
            ExpectTrue("A1 state Ready", emptyModel.stateText == L"Ready");
            ExpectTrue("A1 detail No items", emptyModel.progressDetail == L"No items");
            ExpectTrue("A1 copy disabled", !emptyModel.canStart);
            std::printf("A1 state='%ls' detail='%ls' canStart=%d\n",
                        emptyModel.stateText.c_str(), emptyModel.progressDetail.c_str(),
                        emptyModel.canStart ? 1 : 0);
        }
        capture((base + L"a1_1120_empty.bmp").c_str(), 96, 1120, 760);

        // A2: 3 items, one selected, valid destination -> enabled Copy/Move, Ready.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        window.m_hovered = UiHit::None;
        {
            UiModel populatedModel;
            window.BuildUiModel(populatedModel);
            ExpectTrue("A2 state Ready", populatedModel.stateText == L"Ready");
            ExpectTrue("A2 copy enabled with destination", populatedModel.canStart);
            std::printf("A2 destination='%ls' summary='%ls' canStart=%d\n",
                        window.m_destination.c_str(),
                        populatedModel.selectionSummary.c_str(), populatedModel.canStart ? 1 : 0);
        }
        capture((base + L"a2_1120_rows.bmp").c_str(), 96, 1120, 760);

        // A2b: identical rows, empty destination -> disabled Copy/Move (separate evidence).
        SetDestinationForCapture(window, L"");
        window.m_focused = UiHit::AddFolder;
        window.m_focusVisible = true;
        {
            UiModel noDestination;
            window.BuildUiModel(noDestination);
            ExpectTrue("A2b copy disabled without destination", !noDestination.canStart);
        }
        capture((base + L"a2b_1120_no_destination.bmp").c_str(), 96, 1120, 760);

        // Tab order assertion for 02 section 5.3 (populated idle state with valid destination).
        SetDestinationForCapture(window, validDestination);
        {
            UiHit order[24]{};
            const int count = window.BuildFocusOrder(order, 24);
            const UiHit expectedOrder[] = {
                UiHit::AddFiles,        UiHit::AddFolder,        UiHit::Remove,
                UiHit::Clear,           UiHit::SourceField,      UiHit::DestinationField,
                UiHit::Browse,          UiHit::RailModeCopy,     UiHit::RailPolicyOverwrite,
                UiHit::RailVerify,      UiHit::RailTimestamps,   UiHit::RailAttributes,
                UiHit::RailAcl,         UiHit::RailWorkersMinus, UiHit::RailWorkersPlus,
                UiHit::List,            UiHit::Copy,             UiHit::Move,
            };
            const int expectedCount =
                static_cast<int>(sizeof(expectedOrder) / sizeof(expectedOrder[0]));
            ExpectInt("tab order count", count, expectedCount);
            for (int index = 0; index < expectedCount && index < count; ++index) {
                if (order[index] != expectedOrder[index]) {
                    std::printf("FAIL tab order[%d]=%d want %d\n", index,
                                static_cast<int>(order[index]),
                                static_cast<int>(expectedOrder[index]));
                    ++g_failures;
                }
            }
            std::printf("tab order:");
            for (int index = 0; index < count; ++index) {
                std::printf(" %d", static_cast<int>(order[index]));
            }
            std::printf("\n");
        }

        // A6: 880x620, 8 pending rows, one selected, valid destination.
        AddStandardEntries(window, 8);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 96, 880.0f, 620.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        ExpectTrue("A6 eight visible rows", window.m_layout.visibleRows >= 8);
        capture((base + L"a6_880_rows.bmp").c_str(), 96, 880, 620);

        // A3: running, rows consistent with aggregate Copying.
        AddStandardEntries(window, 8);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        window.m_running = true;
        window.m_currentKind = JobKind::Copy;
        window.m_engineState = EngineState::Copying;
        window.m_progress.totalFiles = 8;
        window.m_progress.completedFiles = 3;
        window.m_progress.totalBytes = 8400000000ull;
        window.m_progress.completedBytes = 3150000000ull;
        window.m_progress.currentSpeedBps = 335544320.0;
        window.m_progress.etaSeconds = 12.0;
        window.m_displayProgress = 0.42f;
        window.m_entryStates[0] = ItemState::Done;
        window.m_entryStates[1] = ItemState::Copying;
        window.m_entryStates[2] = ItemState::Done;
        window.m_entryCounters[1].queued = 2;
        window.m_entryCounters[1].done = 1;
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::Pause;
        window.m_focusVisible = true;
        capture((base + L"a3_1120_running.bmp").c_str(), 96, 1120, 760);

        // A4: paused, same rows, Resume + Cancel.
        window.m_paused = true;
        window.m_engineState = EngineState::Paused;
        window.m_progress.etaSeconds = -1.0;
        window.m_focused = UiHit::Resume;
        capture((base + L"a4_1120_paused.bmp").c_str(), 96, 1120, 760);

        // A5: Completed with errors (not Failed), no running speed/ETA, failed row danger.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        window.m_engineState = EngineState::Completed;
        window.m_progress.totalFiles = 3;
        window.m_progress.completedFiles = 3;
        window.m_progress.totalBytes = 3600000000ull;
        window.m_progress.completedBytes = 3600000000ull;
        window.m_progress.failedFiles = 1;
        window.m_lastElapsedSeconds = 42;
        window.m_entryStates[0] = ItemState::Done;
        window.m_entryStates[1] = ItemState::Done;
        window.m_entryStates[2] = ItemState::Failed;
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::Copy;
        window.m_focusVisible = true;
        {
            UiModel completedModel;
            window.BuildUiModel(completedModel);
            ExpectTrue("A5 state Completed with 1 error",
                       completedModel.stateText == L"Completed with 1 error");
            ExpectTrue("A5 no speed text", completedModel.speedText.empty());
            ExpectTrue("A5 no eta text", completedModel.etaText.empty());
            std::printf("A5 state='%ls' detail='%ls'\n", completedModel.stateText.c_str(),
                        completedModel.progressDetail.c_str());
        }
        capture((base + L"a5_1120_completed_errors.bmp").c_str(), 96, 1120, 760);

        // A7-A9: the same coherent populated Ready model at 125/150/200%.
        AddStandardEntries(window, 8);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 120, 1120.0f, 760.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        capture((base + L"a7_1120_rows_125pct.bmp").c_str(), 120, 1400, 950);
        ApplySize(window, hwnd, 144, 1120.0f, 760.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        capture((base + L"a8_1120_rows_150pct.bmp").c_str(), 144, 1680, 1140);
        ApplySize(window, hwnd, 192, 1120.0f, 760.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        capture((base + L"a9_1120_rows_200pct.bmp").c_str(), 192, 2240, 1520);

        // A10: real compact layouts at 720x450 and H=420 (not a crop of the taller render).
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 192, 720.0f, 450.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        capture((base + L"a10_720_compact_rows.bmp").c_str(), 192, 1440, 900);

        ApplySize(window, hwnd, 192, 720.0f, 420.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        {
            const float height = 420.0f;
            ExpectTrue("A10 actionStrip bottom margin 8",
                       std::fabs((height - window.m_layout.actionStrip.bottom) - 8.0f) <= 0.5f);
            ExpectTrue("A10 action bottom margin 36",
                       std::fabs((height - window.m_layout.actionCopy.bottom) - 36.0f) <= 0.5f);
            ExpectTrue("A10 action height 32",
                       std::fabs(theme::Height(window.m_layout.actionCopy) - 32.0f) <= 0.5f);
            ExpectTrue("A10 actions inside strip",
                       window.m_layout.actionCopy.top >= window.m_layout.actionStrip.top &&
                           window.m_layout.actionCopy.bottom <=
                               window.m_layout.actionStrip.bottom);
            std::printf("A10 H=420 stripTop=%.1f stripBottom=%.1f actions=%.1f..%.1f "
                        "bottomMargin=%.1f\n",
                        window.m_layout.actionStrip.top, window.m_layout.actionStrip.bottom,
                        window.m_layout.actionCopy.top, window.m_layout.actionCopy.bottom,
                        height - window.m_layout.actionCopy.bottom);
        }
        capture((base + L"a10_720x420_workarea_clamped.bmp").c_str(), 192, 1440, 840);

        ClearEntries(window);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, L"");
        ApplySize(window, hwnd, 192, 720.0f, 450.0f);
        window.m_focused = UiHit::AddFiles;
        window.m_focusVisible = true;
        capture((base + L"a10_720_compact_empty.bmp").c_str(), 192, 1440, 900);

        // A11: tight 640x360 with rows; same 8-DIP strip / 36-DIP action margins.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 192, 640.0f, 360.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;
        {
            const float height = 360.0f;
            ExpectTrue("A11 actionStrip bottom margin 8",
                       std::fabs((height - window.m_layout.actionStrip.bottom) - 8.0f) <= 0.5f);
            ExpectTrue("A11 action bottom margin 36",
                       std::fabs((height - window.m_layout.actionCopy.bottom) - 36.0f) <= 0.5f);
        }
        capture((base + L"a11_640_tight_rows.bmp").c_str(), 192, 1280, 720);

        // A12: Destination focused with invalid input (focus ring + danger border).
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, L"C:\\Users\\Atszl\\Desktop\\missing destination");
        window.m_destinationInvalid = true;
        window.m_destinationError = L"Choose an existing destination folder";
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::DestinationField;
        window.m_focusVisible = true;
        window.m_hovered = UiHit::None;
        {
            UiModel invalidModel;
            window.BuildUiModel(invalidModel);
            ExpectTrue("A12 destination focused",
                       invalidModel.focused == UiHit::DestinationField &&
                           invalidModel.focusVisible);
            ExpectTrue("A12 destination invalid", !invalidModel.destinationValid);
            ExpectTrue("A12 invalid canStart false", !invalidModel.canStart);
            const D2D1_POINT_2F copyCenter =
                D2D1::Point2F((window.m_layout.actionCopy.left + window.m_layout.actionCopy.right) *
                                  0.5f,
                              (window.m_layout.actionCopy.top + window.m_layout.actionCopy.bottom) *
                                  0.5f);
            const D2D1_POINT_2F moveCenter =
                D2D1::Point2F((window.m_layout.actionMove.left + window.m_layout.actionMove.right) *
                                  0.5f,
                              (window.m_layout.actionMove.top + window.m_layout.actionMove.bottom) *
                                  0.5f);
            const UiHit copyHit = window.HitTest(
                                      POINT{ static_cast<LONG>(copyCenter.x),
                                             static_cast<LONG>(copyCenter.y) })
                                      .hit;
            const UiHit moveHit = window.HitTest(
                                      POINT{ static_cast<LONG>(moveCenter.x),
                                             static_cast<LONG>(moveCenter.y) })
                                      .hit;
            ExpectTrue("A12 Copy not hit-tested", copyHit != UiHit::Copy);
            ExpectTrue("A12 Move not hit-tested", moveHit != UiHit::Move);
            UiHit invalidOrder[24]{};
            const int invalidCount = window.BuildFocusOrder(invalidOrder, 24);
            bool invalidHasCopy = false;
            bool invalidHasMove = false;
            for (int index = 0; index < invalidCount; ++index) {
                if (invalidOrder[index] == UiHit::Copy) invalidHasCopy = true;
                if (invalidOrder[index] == UiHit::Move) invalidHasMove = true;
            }
            ExpectTrue("A12 invalid focus has no Copy", !invalidHasCopy);
            ExpectTrue("A12 invalid focus has no Move", !invalidHasMove);
            window.StartOperation(JobKind::Copy);
            ExpectTrue("A12 StartOperation blocked", !window.m_running);
            std::printf("A12 focused=%d focusVisible=%d destinationValid=%d canStart=%d "
                        "copyHit=%d moveHit=%d focusCount=%d copyFocus=%d moveFocus=%d "
                        "started=%d detail='%ls'\n",
                        static_cast<int>(invalidModel.focused),
                        invalidModel.focusVisible ? 1 : 0,
                        invalidModel.destinationValid ? 1 : 0, invalidModel.canStart ? 1 : 0,
                        static_cast<int>(copyHit), static_cast<int>(moveHit), invalidCount,
                        invalidHasCopy ? 1 : 0, invalidHasMove ? 1 : 0,
                        window.m_running ? 1 : 0,
                        invalidModel.progressDetail.c_str());
        }
        capture((base + L"a12_focus_dest_invalid.bmp").c_str(), 96, 1120, 760);
        // Focused valid destination: 2-DIP accent frame plus the standard focus ring.
        SetDestinationForCapture(window, validDestination);
        window.m_destinationInvalid = false;
        window.m_destinationError.clear();
        window.m_focused = UiHit::DestinationField;
        window.m_focusVisible = true;
        capture((base + L"a12_focus_dest_valid.bmp").c_str(), 96, 1120, 760);
        {
            UiHit order[24]{};
            const int count = window.BuildFocusOrder(order, 24);
            int destinationIndex = -1;
            int browseIndex = -1;
            for (int index = 0; index < count; ++index) {
                if (order[index] == UiHit::DestinationField) destinationIndex = index;
                if (order[index] == UiHit::Browse) browseIndex = index;
            }
            ExpectTrue("A12 destination before Browse",
                       destinationIndex >= 0 && browseIndex == destinationIndex + 1);
            std::printf("A12 focus index destination=%d browse=%d count=%d\n", destinationIndex,
                        browseIndex, count);
        }

        // A13: component-state sample (hover Remove, pressed Clear, focused Verify); coherent
        // Ready model with one selected Pending row and enabled Copy/Move.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::RailVerify;
        window.m_focusVisible = true;
        window.m_hovered = UiHit::Remove;
        window.m_pressed = UiHit::Clear;
        capture((base + L"a13_button_states.bmp").c_str(), 96, 1120, 760);
        window.m_pressed = UiHit::None;
        window.m_hovered = UiHit::None;

        // A17: high-contrast flag path over a coherent Ready model. The host system palette is
        // not changed; this is a code-path/palette capture, not a system-HC claim.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        window.m_highContrast = true;
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        window.m_focused = UiHit::Copy;
        window.m_focusVisible = true;
        capture((base + L"a17_1120_highcontrast_flag.bmp").c_str(), 96, 1120, 760);
        window.m_highContrast = false;

        // Tooltip checks run at tight 640x360 with the same long first row.
        AddStandardEntries(window, 3);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, validDestination);
        ApplySize(window, hwnd, 192, 640.0f, 360.0f);
        window.m_focused = UiHit::List;
        window.m_focusedRow = 0;
        window.m_focusVisible = true;

        // ---- t9: native tooltip for a truncated Name (full path) ----
        window.m_hovered = UiHit::None;
        window.m_hoveredRow = -1;
        const POINT row0Point = DipPoint(192, window.m_layout.listHeaderName.left + 30.0f,
                                         window.m_layout.listBody.top + 16.0f);
        window.OnMouseMove(row0Point);
        ExpectInt("tooltip row0 hover", window.m_hoveredRow, 0);
        ExpectTrue("tooltip visible for long Name", window.m_tooltipVisible);
        wchar_t tooltipClass[64]{};
        GetClassNameW(window.m_tooltip, tooltipClass, 64);
        ExpectTrue("tooltip uses native TOOLTIPS_CLASS",
                   wcscmp(tooltipClass, TOOLTIPS_CLASSW) == 0);
        ExpectTrue("tooltip text is full path", window.m_tooltipText == window.m_entries[0].path);
        ExpectInt("tooltip tool count",
                  SendMessageW(window.m_tooltip, TTM_GETTOOLCOUNT, 0, 0), 1);
        TOOLINFOW toolInfo{};
        toolInfo.cbSize = sizeof(toolInfo);
        toolInfo.hwnd = hwnd;
        toolInfo.uId = reinterpret_cast<UINT_PTR>(hwnd);
        wchar_t nativeText[1024]{};
        toolInfo.lpszText = nativeText;
        SendMessageW(window.m_tooltip, TTM_GETTOOLINFO, 0,
                     reinterpret_cast<LPARAM>(&toolInfo));
        std::printf("tooltip class=%ls visible=%d text='%ls' native='%ls'\n", tooltipClass,
                    window.m_tooltipVisible ? 1 : 0, window.m_tooltipText.c_str(), nativeText);
        ExpectTrue("native tooltip text matches",
                   wcscmp(nativeText, window.m_entries[0].path.c_str()) == 0);
        ExpectTrue("tooltip window visible", IsWindowVisible(window.m_tooltip) != FALSE);
        const POINT row1Point = DipPoint(
            192, window.m_layout.listHeaderName.left + 30.0f,
            window.m_layout.listBody.top + theme::kRowHeight + 16.0f);
        window.OnMouseMove(row1Point);
        ExpectInt("tooltip row1 hover", window.m_hoveredRow, 1);
        ExpectTrue("tooltip hidden for short Name", !window.m_tooltipVisible);
        window.OnMouseMove(row0Point);
        ExpectTrue("tooltip returns with row", window.m_tooltipVisible &&
                                                   window.m_tooltipText ==
                                                       window.m_entries[0].path);
        window.m_settingsOpen = true;
        window.OnMouseMove(row0Point);
        ExpectTrue("tooltip hidden during modal state", !window.m_tooltipVisible);
        window.m_settingsOpen = false;
        window.OnMouseMove(row0Point);
        ExpectTrue("tooltip restored after modal", window.m_tooltipVisible);
        window.HideTooltip();
        ExpectTrue("tooltip hidden on demand", !window.m_tooltipVisible);

        // ---- t9: summary tooltip when the command-row summary is truncated ----
        ApplySize(window, hwnd, 96, 1120.0f, 760.0f);
        const D2D1_RECT_F savedClear = window.m_layout.clearButton;
        window.m_layout.clearButton.right =
            window.m_layout.commandRow.right - theme::kSpace4 - 40.0f;
        window.m_hovered = UiHit::None;
        window.m_hoveredRow = -1;
        const D2D1_RECT_F summaryRect = window.SummaryRectDip();
        const std::wstring summaryText = window.SelectionSummary();
        ExpectTrue("summary target available",
                   !summaryText.empty() && theme::Width(summaryRect) > 8.0f);
        const POINT summaryPoint =
            DipPoint(96, (summaryRect.left + summaryRect.right) * 0.5f,
                     (summaryRect.top + summaryRect.bottom) * 0.5f);
        window.UpdateTooltipForLayout(summaryPoint);
        ExpectTrue("summary tooltip visible", window.m_tooltipVisible);
        ExpectTrue("summary tooltip text", window.m_tooltipText == summaryText);
        window.HideTooltip();
        window.m_layout.clearButton = savedClear;

        // ---- t9: status-detail tooltip when the detail line is truncated ----
        ApplySize(window, hwnd, 192, 640.0f, 360.0f);
        window.m_running = true;
        window.m_engineState = EngineState::Copying;
        window.m_progress.totalFiles = 9;
        window.m_progress.completedFiles = 3;
        window.m_progress.totalBytes = 5800000000ull;
        window.m_progress.completedBytes = 1300000000ull;
        window.m_progress.currentSpeedBps = 335544320.0;
        window.m_progress.etaSeconds = 12.0;
        window.m_displayProgress = 0.42f;
        const D2D1_RECT_F savedDetail = window.m_layout.detailText;
        window.m_layout.detailText.right = window.m_layout.detailText.left + 60.0f;
        const std::wstring detailText =
            window.ProgressDetailForModel(theme::Width(window.m_layout.stateText));
        ExpectTrue("detail target available", !detailText.empty());
        const POINT detailPoint =
            DipPoint(192, (window.m_layout.detailText.left + window.m_layout.detailText.right) *
                              0.5f,
                     (window.m_layout.detailText.top + window.m_layout.detailText.bottom) *
                         0.5f);
        window.UpdateTooltipForLayout(detailPoint);
        ExpectTrue("detail tooltip visible", window.m_tooltipVisible);
        ExpectTrue("detail tooltip text", window.m_tooltipText == detailText);
        window.HideTooltip();
        window.m_layout.detailText = savedDetail;
        window.m_running = false;
        window.m_engineState = EngineState::Idle;
        window.m_progress = CopyProgress{};
        window.m_displayProgress = 0.0f;


        // Final empty compact capture (overwrites the legacy t4 name with the A10 empty state).
        ClearEntries(window);
        ResetRuntimeState(window);
        SetDestinationForCapture(window, L"");
        ApplySize(window, hwnd, 192, 720.0f, 450.0f);
        window.m_focused = UiHit::AddFiles;
        window.m_focusVisible = true;
        capture((base + L"t4_a10_720_compact_empty.bmp").c_str(), 192, 1440, 900);
    }

    window.Shutdown();
    std::printf(g_failures == 0 ? "ALL LAYOUT/INTERACTION CHECKS PASSED\n"
                                : "FAILURES=%d\n",
                g_failures);
    return g_failures == 0 ? 0 : 1;
}
