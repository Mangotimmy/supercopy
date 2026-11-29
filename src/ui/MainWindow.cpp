#include "MainWindow.h"

#include "core/PathUtils.h"
#include "core/ShellIntegration.h"
#include "SettingsDialog.h"

#include <bcrypt.h>
#include <commctrl.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <windowsx.h>

#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cwchar>
#include <cwctype>
#include <thread>

namespace supercopy {
namespace ui {

namespace {

constexpr UINT kMessageProgress = WM_APP + 1;
constexpr UINT kMessageItem = WM_APP + 2;
constexpr UINT kMessageState = WM_APP + 3;
constexpr UINT kMessageInitialLayout = WM_APP + 10;
// Dev/verification harness: open the modal settings window without mouse automation.
constexpr UINT kMessageOpenSettings = WM_APP + 21;
// Updater result (worker -> UI) and Explorer/CLI auto-start request.
constexpr UINT kMessageUpdateResult = WM_APP + 22;
constexpr UINT kMessageBeginShellTransfer = WM_APP + 23;
constexpr int kEditControlId = 1001;

D2D1_RECT_F Rect(float left, float top, float right, float bottom) {
    return D2D1::RectF(left, top, right, bottom);
}

float Width(const D2D1_RECT_F& rect) {
    return rect.right - rect.left;
}

float Height(const D2D1_RECT_F& rect) {
    return rect.bottom - rect.top;
}

bool Contains(const D2D1_RECT_F& rect, float x, float y) {
    return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

D2D1_RECT_F Inset(const D2D1_RECT_F& rect, float amount) {
    return Rect(rect.left + amount, rect.top + amount, rect.right - amount, rect.bottom - amount);
}

// RAII EndPaint so an exception between BeginPaint and EndPaint cannot leave the window
// with an unbalanced paint batch (UI-15).
struct EndPaintGuard {
    HWND hwnd = nullptr;
    PAINTSTRUCT* paint = nullptr;
    ~EndPaintGuard() {
        if (hwnd != nullptr && paint != nullptr) {
            EndPaint(hwnd, paint);
        }
    }
};

UINT QueryWindowDpi(HWND hwnd) {
    // Per-monitor DPI, resolved dynamically so the binary stays Win7-compatible.
    // 1) user32!GetDpiForWindow (Win10 1607+) - the window's actual effective DPI.
    using GetDpiForWindowFn = UINT(WINAPI*)(HWND);
    static const GetDpiForWindowFn getDpiForWindow = []() -> GetDpiForWindowFn {
        FARPROC proc = GetProcAddress(GetModuleHandleW(L"user32.dll"), "GetDpiForWindow");
#pragma warning(push)
#pragma warning(disable : 4191) // FARPROC -> typed function pointer is intentional here
        return reinterpret_cast<GetDpiForWindowFn>(proc);
#pragma warning(pop)
    }();
    if (getDpiForWindow != nullptr) {
        const UINT dpi = getDpiForWindow(hwnd);
        if (dpi != 0) {
            return dpi;
        }
    }

    // 2) Shcore!GetDpiForMonitor (Win8.1+).
    using GetDpiForMonitorFn = HRESULT(WINAPI*)(HMONITOR, int, UINT*, UINT*);
    static const GetDpiForMonitorFn getDpiForMonitor = []() -> GetDpiForMonitorFn {
        HMODULE shcore = LoadLibraryW(L"shcore.dll");
        if (shcore == nullptr) {
            return nullptr;
        }
        FARPROC proc = GetProcAddress(shcore, "GetDpiForMonitor");
#pragma warning(push)
#pragma warning(disable : 4191) // FARPROC -> typed function pointer is intentional here
        return reinterpret_cast<GetDpiForMonitorFn>(proc);
#pragma warning(pop)
    }();
    if (getDpiForMonitor != nullptr) {
        UINT dpiX = 0;
        UINT dpiY = 0;
        const HMONITOR monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if (SUCCEEDED(getDpiForMonitor(monitor, 0 /*MDT_EFFECTIVE_DPI*/, &dpiX, &dpiY)) &&
            dpiX != 0) {
            return dpiX;
        }
    }

    // 3) Win7 fallback: system DPI from a display DC.
    HDC dc = CreateDCW(L"DISPLAY", nullptr, nullptr, nullptr);
    if (dc == nullptr) {
        return 96;
    }
    const int dpi = GetDeviceCaps(dc, LOGPIXELSX);
    DeleteDC(dc);
    return dpi > 0 ? static_cast<UINT>(dpi) : 96;
}

bool GetWindowWorkArea(HWND hwnd, RECT& workArea) {
    MONITORINFO monitor{};
    monitor.cbSize = sizeof(monitor);
    if (GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &monitor) == FALSE) {
        return false;
    }
    workArea = monitor.rcWork;
    return true;
}

// Sizes the window so its content follows a DIP-based design regardless of the monitor DPI,
// clamped to the work area. DWM's WM_DPICHANGED suggestion alone is not enough: on a 200%
// monitor it can shrink the physical window below the minimum usable layout.
void FitWindowToDipSize(HWND hwnd, UINT dpi, int dipWidth, int dipHeight, bool center) {
    if (hwnd == nullptr) {
        return;
    }
    const float scale = static_cast<float>(dpi == 0 ? 96 : dpi) / 96.0f;
    int width = static_cast<int>(std::lround(static_cast<float>(dipWidth) * scale));
    int height = static_cast<int>(std::lround(static_cast<float>(dipHeight) * scale));

    RECT workArea{};
    const bool haveWorkArea = GetWindowWorkArea(hwnd, workArea);
    const int workLeft = static_cast<int>(workArea.left);
    const int workTop = static_cast<int>(workArea.top);
    const int workRight = static_cast<int>(workArea.right);
    const int workBottom = static_cast<int>(workArea.bottom);
    if (haveWorkArea) {
        width = std::min(width, workRight - workLeft);
        height = std::min(height, workBottom - workTop);
    }

    RECT current{};
    GetWindowRect(hwnd, &current);
    int left = current.left;
    int top = current.top;
    if (haveWorkArea) {
        if (center) {
            left = workLeft + ((workRight - workLeft) - width) / 2;
            top = workTop + ((workBottom - workTop) - height) / 2;
        } else {
            left = std::clamp(left, workLeft, std::max(workLeft, workRight - width));
            top = std::clamp(top, workTop, std::max(workTop, workBottom - height));
        }
    }
    SetWindowPos(hwnd, nullptr, left, top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
}

std::wstring TrimCopy(const std::wstring& text) {
    const size_t begin = text.find_first_not_of(L" \t\r\n");
    if (begin == std::wstring::npos) {
        return L"";
    }
    const size_t end = text.find_last_not_of(L" \t\r\n");
    return text.substr(begin, end - begin + 1);
}

std::wstring PathKey(const std::wstring& path) {
    std::wstring key = PathUtils::NormalizePath(path);
    std::transform(key.begin(), key.end(), key.begin(), [](wchar_t character) {
        return static_cast<wchar_t>(::towlower(character));
    });
    return key;
}

std::wstring FormatBytes(uint64_t bytes) {
    wchar_t buffer[64]{};
    if (bytes < 1024ull) {
        swprintf_s(buffer, L"%llu B", static_cast<unsigned long long>(bytes));
    } else if (bytes < 1024ull * 1024ull) {
        swprintf_s(buffer, L"%.1f KB", static_cast<double>(bytes) / 1024.0);
    } else if (bytes < 1024ull * 1024ull * 1024ull) {
        swprintf_s(buffer, L"%.1f MB", static_cast<double>(bytes) / (1024.0 * 1024.0));
    } else {
        swprintf_s(buffer, L"%.2f GB", static_cast<double>(bytes) / (1024.0 * 1024.0 * 1024.0));
    }
    return std::wstring(buffer);
}

// UI size formatting (contract examples use one decimal: "1.2 GB"). The tray/tooltip code
// keeps FormatBytes() so existing text stays unchanged.
std::wstring FormatBytesForUi(uint64_t bytes) {
    wchar_t buffer[64]{};
    if (bytes < 1024ull) {
        swprintf_s(buffer, L"%llu B", static_cast<unsigned long long>(bytes));
    } else if (bytes < 1024ull * 1024ull) {
        swprintf_s(buffer, L"%.1f KB", static_cast<double>(bytes) / 1024.0);
    } else if (bytes < 1024ull * 1024ull * 1024ull) {
        swprintf_s(buffer, L"%.1f MB", static_cast<double>(bytes) / (1024.0 * 1024.0));
    } else {
        swprintf_s(buffer, L"%.1f GB", static_cast<double>(bytes) / (1024.0 * 1024.0 * 1024.0));
    }
    return std::wstring(buffer);
}

std::wstring FormatSpeed(double bytesPerSecond) {
    if (bytesPerSecond <= 0.0) {
        return L"";
    }
    return FormatBytes(static_cast<uint64_t>(bytesPerSecond)) + L"/s";
}

std::wstring FormatEta(double seconds) {
    if (seconds < 0.0 || seconds > 359999.0) {
        return L"";
    }
    const uint64_t total = static_cast<uint64_t>(seconds);
    const uint64_t hours = total / 3600;
    const uint64_t minutes = (total % 3600) / 60;
    const uint64_t secs = total % 60;
    wchar_t buffer[64]{};
    if (hours > 0) {
        swprintf_s(buffer, L"ETA %llu:%02llu:%02llu",
                   static_cast<unsigned long long>(hours),
                   static_cast<unsigned long long>(minutes),
                   static_cast<unsigned long long>(secs));
    } else {
        swprintf_s(buffer, L"ETA %02llu:%02llu",
                   static_cast<unsigned long long>(minutes),
                   static_cast<unsigned long long>(secs));
    }
    return std::wstring(buffer);
}

bool ComputeFileSha256(const std::wstring& path, std::array<uint8_t, 32>& digest) {
    BCRYPT_ALG_HANDLE algorithm = nullptr;
    if (!BCRYPT_SUCCESS(BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_SHA256_ALGORITHM, nullptr,
                                                    0))) {
        return false;
    }
    BCRYPT_HASH_HANDLE hash = nullptr;
    bool ok = BCRYPT_SUCCESS(BCryptCreateHash(algorithm, &hash, nullptr, 0, nullptr, 0, 0));

    ScopedHandle file;
    if (ok) {
        file.Reset(CreateFileW(PathUtils::ToExtendedPath(path).c_str(), GENERIC_READ,
                               FILE_SHARE_READ, nullptr, OPEN_EXISTING,
                               FILE_FLAG_SEQUENTIAL_SCAN, nullptr));
        ok = file.IsValid();
    }

    std::vector<uint8_t> buffer(64 * 1024);
    while (ok) {
        DWORD bytesRead = 0;
        if (!ReadFile(file.Get(), buffer.data(), static_cast<DWORD>(buffer.size()), &bytesRead,
                      nullptr)) {
            ok = false;
            break;
        }
        if (bytesRead == 0) {
            break;
        }
        if (!BCRYPT_SUCCESS(BCryptHashData(hash, buffer.data(), bytesRead, 0))) {
            ok = false;
            break;
        }
    }
    if (ok) {
        ok = BCRYPT_SUCCESS(BCryptFinishHash(hash, digest.data(),
                                             static_cast<ULONG>(digest.size()), 0));
    }

    if (hash != nullptr) {
        BCryptDestroyHash(hash);
    }
    BCryptCloseAlgorithmProvider(algorithm, 0);
    return ok;
}

bool IsTerminalState(EngineState state) {
    return state == EngineState::Completed || state == EngineState::Cancelled ||
           state == EngineState::Failed;
}

// ---------------------------------------------------------------------------------------------
// Window / DPI / accessibility helpers (design contract 2.2, 3.1, 4.4, 5.4)
// ---------------------------------------------------------------------------------------------

bool FontFamilyExists(const wchar_t* family) {
    LOGFONTW logFont{};
    logFont.lfCharSet = DEFAULT_CHARSET;
    for (size_t index = 0; index + 1 < LF_FACESIZE && family[index] != L'\0'; ++index) {
        logFont.lfFaceName[index] = family[index];
    }
    HDC dc = GetDC(nullptr);
    if (dc == nullptr) {
        return false;
    }
    BOOL found = FALSE;
    EnumFontFamiliesExW(dc, &logFont,
                        [](const LOGFONTW*, const TEXTMETRICW*, DWORD, LPARAM lParam) -> int {
                            *reinterpret_cast<BOOL*>(lParam) = TRUE;
                            return 0;
                        },
                        reinterpret_cast<LPARAM>(&found), 0);
    ReleaseDC(nullptr, dc);
    return found != FALSE;
}

// One-time family resolution shared by the native EDIT (contract 2.2 / 3.11): Segoe UI Variable
// Text when present, Segoe UI otherwise. Initialized once, then cached for the process.
const wchar_t* UiFontFamily() {
    static const bool variableAvailable = FontFamilyExists(theme::kFontFamilyVariable);
    return variableAvailable ? theme::kFontFamilyVariable : theme::kFontFamilyFallback;
}

COLORREF RgbFromColor(const theme::Color& color) {
    return RGB((color.rgb >> 16) & 0xFFu, (color.rgb >> 8) & 0xFFu, color.rgb & 0xFFu);
}

bool QueryHighContrastEnabled() {
    HIGHCONTRASTW highContrast{};
    highContrast.cbSize = sizeof(highContrast);
    if (SystemParametersInfoW(SPI_GETHIGHCONTRAST, sizeof(highContrast), &highContrast, 0) ==
        FALSE) {
        return false;
    }
    return (highContrast.dwFlags & HCF_HIGHCONTRASTON) != 0;
}

bool QueryReducedMotion() {
    BOOL animation = TRUE;
    if (SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &animation, 0) == FALSE) {
        return false;
    }
    return animation == FALSE;
}

void ClientToWindowSize(HWND hwnd, int clientWidth, int clientHeight, int& windowWidth,
                        int& windowHeight) {
    RECT rect{ 0, 0, clientWidth, clientHeight };
    const DWORD style = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE));
    const DWORD exStyle = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE));
    AdjustWindowRectEx(&rect, style, TRUE, exStyle);
    windowWidth = rect.right - rect.left;
    windowHeight = rect.bottom - rect.top;
}

// Sizes the window from a DIP client size before it is shown (contract 4.4: no show-then-resize
// flash). The window is clamped to the work area; the layout then picks regular/compact itself.
void SizeWindowToClientDip(HWND hwnd, UINT dpi, float dipWidth, float dipHeight, bool center) {
    if (hwnd == nullptr) {
        return;
    }
    const float scale = (dpi == 0 ? 96.0f : static_cast<float>(dpi)) / 96.0f;
    const int clientWidth = std::max(1, static_cast<int>(std::lround(dipWidth * scale)));
    const int clientHeight = std::max(1, static_cast<int>(std::lround(dipHeight * scale)));
    int windowWidth = clientWidth;
    int windowHeight = clientHeight;
    ClientToWindowSize(hwnd, clientWidth, clientHeight, windowWidth, windowHeight);

    RECT work{};
    const bool haveWorkArea = GetWindowWorkArea(hwnd, work);
    if (haveWorkArea) {
        windowWidth = std::min(windowWidth, static_cast<int>(work.right - work.left));
        windowHeight = std::min(windowHeight, static_cast<int>(work.bottom - work.top));
    }

    RECT current{};
    GetWindowRect(hwnd, &current);
    int left = current.left;
    int top = current.top;
    if (haveWorkArea) {
        const int workWidth = static_cast<int>(work.right - work.left);
        const int workHeight = static_cast<int>(work.bottom - work.top);
        if (center) {
            left = static_cast<int>(work.left) + (workWidth - windowWidth) / 2;
            top = static_cast<int>(work.top) + (workHeight - windowHeight) / 2;
        } else {
            left = std::clamp(left, static_cast<int>(work.left),
                              std::max(static_cast<int>(work.left),
                                       static_cast<int>(work.right) - windowWidth));
            top = std::clamp(top, static_cast<int>(work.top),
                             std::max(static_cast<int>(work.top),
                                      static_cast<int>(work.bottom) - windowHeight));
        }
    }
    SetWindowPos(hwnd, nullptr, left, top, windowWidth, windowHeight,
                 SWP_NOZORDER | SWP_NOACTIVATE);
}

// Minimum window size for WM_GETMINMAXINFO (contract 4.5): 880x620 DIP when the work area allows
// it, otherwise the work-area-aware minimum. The menu is included in the non-client height.
void MinimumWindowSize(HWND hwnd, UINT dpi, int& minWidth, int& minHeight) {
    const float scale = (dpi == 0 ? 96.0f : static_cast<float>(dpi)) / 96.0f;
    float clientWidthDip = 880.0f;
    float clientHeightDip = 620.0f;
    RECT work{};
    if (GetWindowWorkArea(hwnd, work)) {
        const float workWidthDip = static_cast<float>(work.right - work.left) / scale;
        const float workHeightDip = static_cast<float>(work.bottom - work.top) / scale;
        if (workWidthDip < 880.0f) {
            clientWidthDip =
                std::min(workWidthDip, std::max(640.0f, workWidthDip - 80.0f));
        }
        if (workHeightDip < 620.0f) {
            clientHeightDip =
                std::min(workHeightDip, std::max(400.0f, workHeightDip - 80.0f));
        }
    }
    const int clientWidth = std::max(1, static_cast<int>(std::lround(clientWidthDip * scale)));
    const int clientHeight = std::max(1, static_cast<int>(std::lround(clientHeightDip * scale)));
    int windowWidth = clientWidth;
    int windowHeight = clientHeight;
    ClientToWindowSize(hwnd, clientWidth, clientHeight, windowWidth, windowHeight);
    minWidth = windowWidth;
    minHeight = windowHeight;
}

// Same segment geometry as the renderer's DrawSegmented (contract 3.6): 2-DIP inset, 4-DIP gaps.
int RailSegmentIndex(const D2D1_RECT_F& rect, int count, float x, float y) {
    if (count <= 0 || !Contains(rect, x, y)) {
        return -1;
    }
    const D2D1_RECT_F inner = Inset(rect, theme::kSegmentInset);
    const float gap = theme::kSegmentGap;
    const float segmentWidth =
        (Width(inner) - gap * static_cast<float>(count - 1)) / static_cast<float>(count);
    if (segmentWidth <= 0.0f) {
        return -1;
    }
    for (int index = 0; index < count; ++index) {
        const float left = inner.left + static_cast<float>(index) * (segmentWidth + gap);
        if (x >= left && x <= left + segmentWidth) {
            return index;
        }
    }
    return -1;
}

std::wstring FormatDurationSeconds(uint64_t seconds) {
    const uint64_t hours = seconds / 3600;
    const uint64_t minutes = (seconds % 3600) / 60;
    const uint64_t secs = seconds % 60;
    wchar_t buffer[32]{};
    if (hours > 0) {
        swprintf_s(buffer, L"%llu:%02llu:%02llu", static_cast<unsigned long long>(hours),
                   static_cast<unsigned long long>(minutes),
                   static_cast<unsigned long long>(secs));
    } else {
        swprintf_s(buffer, L"%02llu:%02llu", static_cast<unsigned long long>(minutes),
                   static_cast<unsigned long long>(secs));
    }
    return std::wstring(buffer);
}

std::wstring FormatRemainingSeconds(double seconds) {
    if (seconds < 0.0 || seconds > 359999.0) {
        return std::wstring();
    }
    const uint64_t total = static_cast<uint64_t>(std::lround(seconds));
    if (total >= 60) {
        const uint64_t minutes = (total + 59) / 60;
        return std::to_wstring(minutes) + L" min remaining";
    }
    return std::to_wstring(std::max<uint64_t>(1, total)) + L" s remaining";
}

void SplitBytes(uint64_t bytes, double& value, const wchar_t*& unit) {
    if (bytes < 1024ull) {
        value = static_cast<double>(bytes);
        unit = L"B";
    } else if (bytes < 1024ull * 1024ull) {
        value = static_cast<double>(bytes) / 1024.0;
        unit = L"KB";
    } else if (bytes < 1024ull * 1024ull * 1024ull) {
        value = static_cast<double>(bytes) / (1024.0 * 1024.0);
        unit = L"MB";
    } else {
        value = static_cast<double>(bytes) / (1024.0 * 1024.0 * 1024.0);
        unit = L"GB";
    }
}

const wchar_t* ItemStateText(ItemState state) {
    switch (state) {
    case ItemState::Pending:   return L"Pending";
    case ItemState::Queued:    return L"Queued";
    case ItemState::Copying:   return L"Copying";
    case ItemState::Paused:    return L"Paused";
    case ItemState::Done:      return L"Done";
    case ItemState::Failed:    return L"Failed";
    case ItemState::Skipped:   return L"Skipped";
    case ItemState::Cancelled: return L"Cancelled";
    }
    return L"Pending";
}

std::wstring EngineStateText(EngineState state) {
    if (state == EngineState::Idle) {
        return L"Ready";
    }
    return std::wstring(StateMachineHarness::StateToString(state));
}

bool ShowOpenDialog(HWND owner, bool pickFolders, bool multiSelect,
                    std::vector<std::wstring>& outPaths) {
    void* rawDialog = nullptr;
    const HRESULT createResult = CoCreateInstance(CLSID_FileOpenDialog, nullptr,
                                                  CLSCTX_INPROC_SERVER, IID_IFileOpenDialog,
                                                  &rawDialog);
    if (FAILED(createResult) || rawDialog == nullptr) {
        return false;
    }
    ComPtr<IFileOpenDialog> dialog;
    dialog.Attach(static_cast<IFileOpenDialog*>(rawDialog));

    FILEOPENDIALOGOPTIONS options = 0;
    if (FAILED(dialog->GetOptions(&options))) {
        return false;
    }
    options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
    if (pickFolders) {
        options |= FOS_PICKFOLDERS;
    } else {
        options |= FOS_FILEMUSTEXIST;
    }
    if (multiSelect) {
        options |= FOS_ALLOWMULTISELECT;
    } else {
        options &= ~static_cast<FILEOPENDIALOGOPTIONS>(FOS_ALLOWMULTISELECT);
    }
    if (FAILED(dialog->SetOptions(options))) {
        // Some Windows 7/8 builds reject FOS_ALLOWMULTISELECT for folder pickers; retry
        // single-select rather than failing the whole dialog.
        options &= ~static_cast<FILEOPENDIALOGOPTIONS>(FOS_ALLOWMULTISELECT);
        if (FAILED(dialog->SetOptions(options))) {
            return false;
        }
    }
    if (FAILED(dialog->Show(owner))) {
        return false; // user cancelled or dialog failed
    }

    ComPtr<IShellItemArray> results;
    if (FAILED(dialog->GetResults(results.GetAddressOf())) || !results) {
        return false;
    }
    DWORD count = 0;
    if (FAILED(results->GetCount(&count))) {
        return false;
    }
    for (DWORD index = 0; index < count; ++index) {
        ComPtr<IShellItem> item;
        if (FAILED(results->GetItemAt(index, item.GetAddressOf())) || !item) {
            continue;
        }
        LPWSTR path = nullptr;
        if (SUCCEEDED(item->GetDisplayName(SIGDN_FILESYSPATH, &path)) && path != nullptr) {
            outPaths.emplace_back(path);
            CoTaskMemFree(path);
        }
    }
    return !outPaths.empty();
}

} // namespace

MainWindow::MainWindow() {
    m_engine = std::make_unique<CopyEngine>();
    m_options.workers = 0; // auto
    m_options.verify = false;
    m_options.preserveTimestamps = true;
    m_options.preserveAttributes = true;
    m_options.preserveAcl = false;
    m_options.conflict = ConflictPolicy::Overwrite;
}

MainWindow::~MainWindow() {
    Shutdown();
}

bool MainWindow::Create(HINSTANCE instance, int showCommand) {
    m_instance = instance;
    if (!m_renderer.Initialize()) {
        return false;
    }

    m_appIcon = LoadIconW(instance, MAKEINTRESOURCEW(1));
    if (m_appIcon == nullptr) {
        m_appIcon = LoadIconW(nullptr, IDI_APPLICATION);
    }

    WNDCLASSEXW windowClass{};
    windowClass.cbSize = sizeof(WNDCLASSEXW);
    windowClass.style = CS_HREDRAW | CS_VREDRAW;
    windowClass.lpfnWndProc = &MainWindow::WndProcThunk;
    windowClass.hInstance = instance;
    windowClass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    windowClass.hIcon = m_appIcon;
    windowClass.hIconSm = m_appIcon;
    windowClass.lpszClassName = kClassName;
    windowClass.hbrBackground = nullptr;
    RegisterClassExW(&windowClass); // ERROR_CLASS_ALREADY_EXISTS is fine

    // Create hidden, resolve the effective DPI, size from the 1120x760 DIP design and only
    // then show: the window must never appear at a default size and resize afterwards
    // (contract 4.4). OnCreate has already created the menu and the native EDIT.
    HWND hwnd = CreateWindowExW(0, kClassName, L"SuperCopy", WS_OVERLAPPEDWINDOW,
                                CW_USEDEFAULT, CW_USEDEFAULT, 640, 480, nullptr, nullptr,
                                instance, this);
    if (hwnd == nullptr) {
        return false;
    }

    m_dpi = QueryWindowDpi(hwnd);
    m_renderer.OnDpiChanged(m_dpi, hwnd);
    UpdateEditFont();
    RebuildEditBrush();
    ComputeLayout();
    UpdateEditPosition();
    SizeWindowToClientDip(hwnd, m_dpi, 1120.0f, 760.0f, true);
    ComputeLayout();
    UpdateEditPosition();
    ShowWindow(hwnd, showCommand);
    UpdateWindow(hwnd);

    // The effective per-monitor DPI can still settle once the message pump runs; re-check it
    // without resizing from scratch (OnInitialLayout only applies a real DPI change).
    PostMessageW(hwnd, kMessageInitialLayout, 0, 0);
    return true;
}

int MainWindow::RunMessageLoop() {
    MSG message{};
    while (GetMessageW(&message, nullptr, 0, 0) > 0) {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    return static_cast<int>(message.wParam);
}

bool MainWindow::ShutdownFailure() const {
    return m_shutdownTimedOut || m_uiException || m_renderer.HasError();
}

void MainWindow::Shutdown() {
    if (m_hwnd != nullptr) {
        m_postTarget.store(nullptr);
        m_tornDown.store(true);
        const bool joined = StopEngineBounded();
        if (m_engine) {
            m_engine->SetProgressCallback(nullptr);
            m_engine->SetItemStatusCallback(nullptr);
            m_engine->SetConflictCallback(nullptr);
            m_engine->SetStateChangeCallback(nullptr);
        }
        DestroyWindow(m_hwnd);
        m_hwnd = nullptr;
        if (!joined) {
            m_shutdownTimedOut = true;
        }
    }

    if (m_engine) {
        if (m_shutdownTimedOut) {
            // UI-1 last resort: never run the engine's joining destructor while a worker is
            // still alive (that would park exit forever / risk callback UAF). Leak it and let
            // process exit reap the threads; the non-zero exit code surfaces the timeout.
            // N5 (accepted residual): if an external quit bypasses WM_CLOSE/OnDestroy entirely,
            // this path may not run; main() folds ShutdownFailure() into the return code to
            // cover the normal close paths.
            (void)m_engine.release();
            m_uiException = true;
        } else {
            // Destroyed while every UI member (snapshot mutex/state) is still alive (UI-1).
            m_engine.reset();
        }
    }

    if (m_editFont != nullptr) {
        DeleteObject(m_editFont);
        m_editFont = nullptr;
    }
    if (m_editBrush != nullptr) {
        DeleteObject(m_editBrush);
        m_editBrush = nullptr;
    }
    m_edit = nullptr;
}

bool MainWindow::RunSelfTest(const std::wstring& copySource,
                              const std::wstring& copyDestination) {
    if (m_hwnd == nullptr) {
        return false;
    }
    m_selfTestMode = true;
    m_paintCount = 0;
    m_lastDrawResult = S_FALSE;
    ShowWindow(m_hwnd, SW_SHOWNORMAL);
    InvalidateRect(m_hwnd, nullptr, FALSE);
    UpdateWindow(m_hwnd);

    MSG message{};
    bool quitReceived = false;
    int quitCode = 0;
    const auto pumpMessagesFor = [&message, &quitReceived, &quitCode](long long durationMs) {
        const auto until = std::chrono::steady_clock::now() + std::chrono::milliseconds(durationMs);
        while (std::chrono::steady_clock::now() < until && !quitReceived) {
            while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE) != FALSE) {
                if (message.message == WM_QUIT) {
                    quitReceived = true;
                    quitCode = static_cast<int>(message.wParam);
                    return;
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            Sleep(5);
        }
    };

    bool ok = true;
    const auto requireOk = [&ok](bool condition) {
        if (!condition) {
            ok = false;
        }
    };

    // 1. Initial frame must be a fully successful draw (not a skipped S_FALSE).
    pumpMessagesFor(120);
    requireOk(m_lastDrawResult == S_OK);
    requireOk(m_paintCount >= 1);

    // 1b. Settings persistence roundtrip through the real file API (temp location only).
    {
        wchar_t tempPath[MAX_PATH] = { 0 };
        const DWORD tempLength = GetTempPathW(MAX_PATH, tempPath);
        bool settingsOk = tempLength > 0 && tempLength < MAX_PATH;
        if (settingsOk) {
            const std::wstring directory = PathUtils::CombinePath(
                std::wstring(tempPath, tempLength),
                L"supercopy_selftest_settings_" + std::to_wstring(GetCurrentProcessId()));
            PathUtils::EnsureDirectoryExists(directory);
            const std::wstring settingsFile = PathUtils::CombinePath(directory, L"settings.json");

            Settings probe = Settings::Defaults();
            probe.workers = 5;
            probe.verifyByDefault = true;
            probe.closeToTray = true;
            probe.minimizeToTray = true;
            probe.defaultConflictPolicy = ConflictPolicy::Rename;
            probe.soundEnabled = false;
            probe.logPath = L"C:\\selftest\\supercopy.log";

            Settings loaded;
            std::wstring settingsError;
            settingsOk =
                probe.SaveToFile(settingsFile) &&
                Settings::LoadFromFile(settingsFile, loaded, &settingsError) &&
                loaded.workers == probe.workers &&
                loaded.verifyByDefault == probe.verifyByDefault &&
                loaded.closeToTray == probe.closeToTray &&
                loaded.minimizeToTray == probe.minimizeToTray &&
                loaded.defaultConflictPolicy == probe.defaultConflictPolicy &&
                loaded.soundEnabled == probe.soundEnabled &&
                loaded.logPath == probe.logPath;
            DeleteFileW(PathUtils::ToExtendedPath(settingsFile).c_str());
            RemoveDirectoryW(PathUtils::ToExtendedPath(directory).c_str());
        }
        requireOk(settingsOk);
    }

    // 1c. Tray initialization: add/modify/delete a probe icon through Shell_NotifyIconW.
    requireOk(m_trayAvailable);
    if (m_appIcon != nullptr) {
        requireOk(m_tray.SelfTest(m_hwnd, m_appIcon));
    } else {
        ok = false;
    }

    // 1d. Hide/show roundtrip and TaskbarCreated re-registration (PH2-1/PH2-14).
    HideToTray();
    requireOk(IsWindowVisible(m_hwnd) == FALSE);
    ShowFromTray();
    requireOk(IsWindowVisible(m_hwnd) != FALSE);
    m_lastDrawResult = S_FALSE;
    InvalidateRect(m_hwnd, nullptr, TRUE);
    UpdateWindow(m_hwnd);
    pumpMessagesFor(80);
    requireOk(m_lastDrawResult == S_OK);

    // Simulate Explorer restarting: the shell drops the icon, then broadcasts TaskbarCreated.
    m_tray.Remove();
    if (m_taskbarCreatedMessage != 0) {
        SendMessageW(m_hwnd, m_taskbarCreatedMessage, 0, 0);
    } else {
        ok = false;
    }
    pumpMessagesFor(80);
    requireOk(m_trayAvailable);
    requireOk(m_tray.IsAdded());

    // 2. Exercise the WM_DPICHANGED path (same DPI, re-applied through the real handler).
    {
        RECT current{};
        GetWindowRect(m_hwnd, &current);
        SendMessageW(m_hwnd, WM_DPICHANGED, MAKEWPARAM(m_dpi, m_dpi),
                     reinterpret_cast<LPARAM>(&current));
        m_lastDrawResult = S_FALSE;
        InvalidateRect(m_hwnd, nullptr, TRUE);
        UpdateWindow(m_hwnd);
    }
    pumpMessagesFor(100);
    requireOk(m_lastDrawResult == S_OK);

    // 3. Loop resize + forced device-loss/recreate; every recreated frame must be S_OK.
    for (int cycle = 0; cycle < 3; ++cycle) {
        FitWindowToDipSize(m_hwnd, m_dpi, 900 + cycle * 40, 620 + cycle * 30, false);
        m_lastDrawResult = S_FALSE; // a stale S_OK must not mask a failed repaint (N4)
        InvalidateRect(m_hwnd, nullptr, TRUE);
        UpdateWindow(m_hwnd);
        pumpMessagesFor(60);
        requireOk(m_lastDrawResult == S_OK);

        m_renderer.ReleaseDeviceResources();
        m_lastDrawResult = S_FALSE;
        InvalidateRect(m_hwnd, nullptr, TRUE);
        UpdateWindow(m_hwnd);
        pumpMessagesFor(60);
        requireOk(m_lastDrawResult == S_OK);
        requireOk(!m_renderer.HasError());
    }

    // 4. Optional real transfer through the UI path. When --sources preloaded the list, this
    //    path also verifies the CLI parsing and the --move semantic.
    const bool preloaded = !m_entries.empty();
    if (!copyDestination.empty() && (preloaded || !copySource.empty())) {
        std::wstring primarySource = copySource;
        JobKind transferKind = JobKind::Copy;
        if (preloaded) {
            primarySource = m_entries.front().path;
            transferKind = m_cliMoveRequested ? JobKind::Move : JobKind::Copy;
        }
        const uint64_t sourceSize = PathUtils::GetFileSize(primarySource);
        std::array<uint8_t, 32> sourceHash{};
        const bool sourceHashed = ComputeFileSha256(primarySource, sourceHash);

        m_destination = copyDestination;
        if (m_edit != nullptr) {
            SetWindowTextW(m_edit, copyDestination.c_str());
        }
        if (!preloaded) {
            AddPaths({ copySource });
        }
        StartOperation(transferKind);

        const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(20);
        while (std::chrono::steady_clock::now() < deadline && !quitReceived && m_running) {
            pumpMessagesFor(20);
        }
        // Give the terminal snapshot a moment to be applied.
        pumpMessagesFor(120);

        const std::wstring destinationFile =
            PathUtils::CombinePath(copyDestination, PathUtils::GetFileName(primarySource));
        std::array<uint8_t, 32> destinationHash{};
        const bool destinationHashed = ComputeFileSha256(destinationFile, destinationHash);
        bool verified = !m_running && m_engineState == EngineState::Completed && sourceHashed &&
                        destinationHashed && PathUtils::FileExists(destinationFile) &&
                        PathUtils::GetFileSize(destinationFile) == sourceSize &&
                        sourceHash == destinationHash;
        if (transferKind == JobKind::Move) {
            // Move must remove the source file after a successful transfer.
            verified = verified && !PathUtils::FileExists(primarySource);
        }
        requireOk(verified);
        if (preloaded) {
            requireOk(m_cliMoveRequested == (transferKind == JobKind::Move));
        }
    }

    // 5. Close through the normal path and require the WM_QUIT to arrive.
    if (!quitReceived) {
        SendMessageW(m_hwnd, WM_CLOSE, 0, 0);
    }
    pumpMessagesFor(2000);
    requireOk(quitReceived);
    requireOk(quitCode == 0);            // clean WM_QUIT (N4)
    requireOk(!m_shutdownTimedOut);      // bounded shutdown joined every worker (N4)
    requireOk(!m_uiException);           // no swallowed handler/paint exception (N4)
    requireOk(m_paintCount >= 3);
    requireOk(!m_renderer.HasError());
    return ok;
}

void MainWindow::SetSelfTestRenderFailure(bool enabled) {
    m_renderer.SetInjectedFailure(enabled ? E_FAIL : S_OK);
}

bool MainWindow::StopEngineBounded() {
    m_shutdownTimedOut = false;
    if (!m_engine) {
        m_running = false;
        m_paused = false;
        return true;
    }

    if (m_engine->IsRunning()) {
        m_engine->Cancel();
    }

    // Bounded wait that keeps pumping messages so the window does not appear frozen (UI-10).
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
    bool joined = false;
    for (;;) {
        const auto now = std::chrono::steady_clock::now();
        if (now >= deadline) {
            break;
        }
        const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now);
        const auto slice = remaining < std::chrono::milliseconds(50)
                               ? remaining
                               : std::chrono::milliseconds(50);
        if (m_engine->WaitFor(slice)) {
            joined = true;
            break;
        }
        PumpPendingMessages();
    }
    if (!joined) {
        joined = m_engine->WaitFor(std::chrono::milliseconds(0));
    }

    m_running = false;
    m_paused = false;
    if (!joined) {
        // Surface the timeout instead of pretending the shutdown was clean (UI-1).
        m_shutdownTimedOut = true;
    }
    return joined;
}

void MainWindow::PumpPendingMessages() {
    MSG message{};
    int dispatched = 0;
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE) != FALSE) {
        if (message.message == WM_QUIT) {
            // Re-post the quit once so the main loop still terminates, then stop pumping. Never
            // continue (that would re-post forever and spin the UI thread, N1).
            PostQuitMessage(static_cast<int>(message.wParam));
            break;
        }
        TranslateMessage(&message);
        DispatchMessageW(&message);
        if (++dispatched >= 64) {
            break; // stay responsive but yield back to the wait loop
        }
    }
}

LRESULT CALLBACK MainWindow::WndProcThunk(HWND hwnd, UINT message, WPARAM wParam,
                                          LPARAM lParam) {
    MainWindow* self = nullptr;
    if (message == WM_NCCREATE) {
        auto* create = reinterpret_cast<CREATESTRUCTW*>(lParam);
        self = static_cast<MainWindow*>(create->lpCreateParams);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(self));
        if (self != nullptr) {
            self->m_hwnd = hwnd;
        }
    } else {
        self = reinterpret_cast<MainWindow*>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    }
    if (self != nullptr) {
        try {
            return self->WndProc(hwnd, message, wParam, lParam);
        } catch (...) {
            self->OnUnhandledException();
            return 0;
        }
    }
    return DefWindowProcW(hwnd, message, wParam, lParam);
}

LRESULT MainWindow::WndProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam) {
    // Explorer broadcast after a restart: re-register the notification icon (PH2-1). The message
    // id is dynamic, so it cannot be a switch case.
    if (m_taskbarCreatedMessage != 0 && message == m_taskbarCreatedMessage) {
        OnTaskbarCreated();
        return 0;
    }
    switch (message) {
    case WM_CREATE:
        return OnCreate() ? 0 : -1;
    case WM_DESTROY:
        OnDestroy();
        return 0;
    case WM_PAINT:
        OnPaint();
        return 0;
    case WM_ERASEBKGND:
        return 1;
    case WM_SIZE:
        OnSize(static_cast<int>(LOWORD(lParam)), static_cast<int>(HIWORD(lParam)));
        return 0;
    case WM_DPICHANGED: {
        const UINT newDpi = HIWORD(wParam);
        const RECT* suggested = reinterpret_cast<const RECT*>(lParam);
        if (suggested != nullptr) {
            OnDpiChanged(newDpi, *suggested);
        } else {
            RECT current{};
            GetWindowRect(hwnd, &current);
            OnDpiChanged(newDpi, current);
        }
        return 0;
    }
    case WM_DISPLAYCHANGE:
        OnSettingChange();
        return 0;
    case WM_SETTINGCHANGE:
        OnSettingChange();
        return 0;
    case WM_GETMINMAXINFO: {
        auto* info = reinterpret_cast<MINMAXINFO*>(lParam);
        if (info != nullptr) {
            int minimumWidth = 0;
            int minimumHeight = 0;
            MinimumWindowSize(hwnd, m_dpi == 0 ? QueryWindowDpi(hwnd) : m_dpi, minimumWidth,
                              minimumHeight);
            info->ptMinTrackSize.x = static_cast<LONG>(minimumWidth);
            info->ptMinTrackSize.y = static_cast<LONG>(minimumHeight);
        }
        return 0;
    }
    case WM_CLOSE:
        OnClose();
        return 0;
    case WM_SYSCOMMAND:
        if ((wParam & 0xFFF0) == SC_MINIMIZE && m_settings.minimizeToTray && m_trayAvailable &&
            !m_selfTestMode) {
            HideToTray();
            return 0;
        }
        return DefWindowProcW(hwnd, message, wParam, lParam);
    case TrayIcon::kTrayMessage:
        OnTrayMessage(lParam);
        return 0;
    case WM_COMMAND:
        OnCommand(LOWORD(wParam), HIWORD(wParam));
        return 0;
    case WM_DROPFILES:
        OnDropFiles(reinterpret_cast<HDROP>(wParam));
        return 0;
    case WM_LBUTTONDOWN:
        OnLeftButtonDown(POINT{ GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam) });
        return 0;
    case WM_LBUTTONUP:
        OnLeftButtonUp(POINT{ GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam) });
        return 0;
    case WM_CAPTURECHANGED:
        if (m_pressed != UiHit::None) {
            m_pressed = UiHit::None;
            Invalidate();
        }
        return 0;
    case WM_MOUSEMOVE:
        OnMouseMove(POINT{ GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam) });
        return 0;
    case WM_MOUSELEAVE:
        OnMouseLeave();
        return 0;
    case WM_SETCURSOR:
        if (LOWORD(lParam) == HTCLIENT) {
            POINT clientPoint{ GET_X_LPARAM(GetMessagePos()), GET_Y_LPARAM(GetMessagePos()) };
            ScreenToClient(hwnd, &clientPoint);
            const HitResult hit = HitTest(clientPoint);
            SetCursor(LoadCursorW(nullptr, hit.hit != UiHit::None ? IDC_HAND : IDC_ARROW));
            return TRUE;
        }
        return DefWindowProcW(hwnd, message, wParam, lParam);
    case WM_SETFOCUS:
        Invalidate();
        return 0;
    case WM_KILLFOCUS:
        HideTooltip();
        m_focusVisible = false;
        m_pressed = UiHit::None;
        Invalidate();
        return 0;
    case WM_ACTIVATEAPP:
        if (wParam == FALSE) {
            HideTooltip();
        }
        return DefWindowProcW(hwnd, message, wParam, lParam);
    case WM_ENTERMENULOOP:
        HideTooltip();
        return DefWindowProcW(hwnd, message, wParam, lParam);
    case WM_MOUSEWHEEL: {
        POINT screenPoint{ GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam) };
        ScreenToClient(hwnd, &screenPoint);
        OnMouseWheel(screenPoint, GET_WHEEL_DELTA_WPARAM(wParam));
        return 0;
    }
    case WM_KEYDOWN:
        OnKeyDown(wParam);
        return 0;
    case WM_CTLCOLOREDIT: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        if (m_highContrast) {
            SetTextColor(dc, GetSysColor(COLOR_WINDOWTEXT));
            SetBkColor(dc, GetSysColor(COLOR_WINDOW));
        } else {
            SetTextColor(dc, RgbFromColor(theme::kTextPrimary));
            SetBkColor(dc, RgbFromColor(theme::kSurface));
        }
        return reinterpret_cast<LRESULT>(m_editBrush);
    }
    case kMessageProgress:
        OnSnapshotProgress();
        return 0;
    case kMessageItem:
        OnSnapshotItem();
        return 0;
    case kMessageState:
        OnSnapshotState();
        return 0;
    case kMessageInitialLayout:
        OnInitialLayout();
        return 0;
    case kMessageOpenSettings:
        OpenSettings();
        return 0;
    case kMessageBeginShellTransfer:
        BeginShellTransfer();
        return 0;
    case kMessageUpdateResult:
        OnUpdateResult();
        return 0;
    case WM_TIMER:
        if (wParam == kSnapshotRetryTimerId) {
            OnSnapshotRetryTimer();
            return 0;
        }
        if (wParam == kMotionTimerId) {
            OnMotionTimer();
            return 0;
        }
        return DefWindowProcW(hwnd, message, wParam, lParam);
    default:
        return DefWindowProcW(hwnd, message, wParam, lParam);
    }
}

bool MainWindow::OnCreate() {
    m_dpi = QueryWindowDpi(m_hwnd);
    // The native menu bar is created before the first layout so the client height it consumes
    // is already part of every rectangle (contract 3.1).
    CreateMenuBar();
    RefreshAccessibilitySettings();
    m_renderer.OnDpiChanged(m_dpi, m_hwnd);
    RebuildEditBrush();

    // Native EDIT for the destination: IME, caret, selection and clipboard stay OS-provided
    // (contract 3.4). WS_TABSTOP is required for the keyboard model.
    m_edit = CreateWindowExW(
        0, L"EDIT", L"",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL | ES_LEFT,
        0, 0, 10, 10, m_hwnd,
        reinterpret_cast<HMENU>(static_cast<INT_PTR>(kEditControlId)), m_instance, nullptr);
    if (m_edit == nullptr) {
        return false;
    }
    m_editSubclassed =
        SetWindowSubclass(m_edit, &MainWindow::EditSubclassProc, 1,
                          reinterpret_cast<DWORD_PTR>(this)) != FALSE;
    UpdateEditFont();
    SendMessageW(m_edit, EM_SETCUEBANNER, TRUE,
                 reinterpret_cast<LPARAM>(L"Choose a destination folder"));
    DragAcceptFiles(m_edit, TRUE);
    DragAcceptFiles(m_hwnd, TRUE);
    CreateTooltip();

    m_postTarget.store(m_hwnd);
    m_taskbarCreatedMessage = RegisterWindowMessageW(L"TaskbarCreated");
    m_engine->SetProgressCallback([this](const CopyProgress& progress) {
        PostProgress(progress);
    });
    m_engine->SetItemStatusCallback([this](const JobItem& item) {
        PostItemState(item.id, item.state);
    });
    m_engine->SetStateChangeCallback([this](EngineState /*from*/, EngineState to) {
        PostEngineState(to);
    });
    m_engine->SetConflictCallback(nullptr);

    // Phase 2: load persisted settings before the first frame, then create the tray icon.
    std::wstring settingsError;
    if (!Settings::Load(m_settings, &settingsError)) {
        m_settings = Settings::Defaults();
        if (!settingsError.empty()) {
            m_resultText = L"Settings: " + settingsError;
            // Move a corrupt settings.json aside so the next save cannot silently destroy the
            // user's original file (PH2-10).
            const std::wstring settingsPath = Settings::DefaultStoragePath();
            if (!settingsPath.empty() && PathUtils::FileExists(settingsPath) &&
                Settings::BackupCorruptFile(settingsPath)) {
                m_resultText += L" (backed up as settings.json.bad)";
            }
        }
    }
    ApplySettingsToUi();
    m_trayAvailable = m_tray.Add(m_hwnd, m_appIcon, L"SuperCopy - Ready");
    if (!m_trayAvailable && m_resultText.empty()) {
        m_resultText = L"Tray icon unavailable";
    }

    ComputeLayout();
    UpdateEditChrome();
    UpdateMenuState();
    return true;
}

void MainWindow::OnDestroy() {
    HideTooltip();
    if (m_tooltip != nullptr) {
        DestroyWindow(m_tooltip);
        m_tooltip = nullptr;
        m_tooltipToolAdded = false;
    }
    m_tray.Remove();
    m_trayAvailable = false;
    m_postTarget.store(nullptr);
    m_tornDown.store(true);
    // Updater worker (PH2B-1): cancel cooperatively (the HTTP loop also has a total deadline)
    // and wait at most 2 s. A slow feed must never freeze shutdown; on timeout the worker is
    // detached and the process exits non-zero. It only touches the shared UpdateJob, never
    // MainWindow, so detaching is safe.
    if (m_updateJob) {
        m_updateJob->postTarget.store(nullptr, std::memory_order_release);
        m_updateJob->cancel.stop.store(true, std::memory_order_release);
    }
    if (m_updateThread.joinable()) {
        const HANDLE native = static_cast<HANDLE>(m_updateThread.native_handle());
        if (WaitForSingleObject(native, 2000) == WAIT_OBJECT_0) {
            m_updateThread.join();
        } else {
            m_updateThread.detach();
            m_uiException = true;
        }
    }
    m_updateRunning.store(false);
    m_updateJob.reset();
    // If WM_CLOSE already reported a join timeout, do not block the destroy path for another
    // 10 seconds: record the failure and let Shutdown leak/detach the engine safely (UI-1).
    const bool alreadyTimedOut = m_shutdownTimedOut;
    const bool joined = alreadyTimedOut ? false : StopEngineBounded();
    if (m_engine) {
        m_engine->SetProgressCallback(nullptr);
        m_engine->SetItemStatusCallback(nullptr);
        m_engine->SetConflictCallback(nullptr);
        m_engine->SetStateChangeCallback(nullptr);
    }
    if (m_hwnd != nullptr) {
        KillTimer(m_hwnd, kSnapshotRetryTimerId);
        KillTimer(m_hwnd, kMotionTimerId);
    }
    m_motionActive = false;
    if (m_edit != nullptr && m_editSubclassed) {
        RemoveWindowSubclass(m_edit, &MainWindow::EditSubclassProc, 1);
        m_editSubclassed = false;
    }
    if (m_menuBar != nullptr && m_hwnd != nullptr) {
        SetMenu(m_hwnd, nullptr);
        DestroyMenu(m_menuBar);
        m_menuBar = nullptr;
    }
    m_edit = nullptr;
    m_hwnd = nullptr;
    const bool failed =
        m_renderer.HasError() || m_uiException || m_shutdownTimedOut || alreadyTimedOut || !joined;
    PostQuitMessage(failed ? 1 : 0);
}

void MainWindow::OnPaint() {
    PAINTSTRUCT paint{};
    HDC dc = BeginPaint(m_hwnd, &paint);
    (void)dc;
    EndPaintGuard endPaint{ m_hwnd, &paint };

    try {
        EnsureSnapshotPosts();
        ComputeLayout();
        // Keep m_destination in sync with the edit control even when the text was set
        // programmatically (Browse, paste, tests): EN_CHANGE is not guaranteed for WM_SETTEXT.
        ReadEditDestination();
        UiModel model;
        BuildUiModel(model);
        const HRESULT result = m_renderer.Draw(m_hwnd, m_layout, model, *this);
        m_lastDrawResult = result;
        if (result == D2DERR_RECREATE_TARGET) {
            InvalidateRect(m_hwnd, nullptr, FALSE);
        } else if (result == S_OK) {
            ++m_paintCount;
        } else if (FAILED(result)) {
            // Renderer errors are sticky only until a later successful frame clears them; do
            // not spin by invalidating here (the self-test inspects m_lastDrawResult).
            m_uiException = m_uiException || m_selfTestMode;
        }
    } catch (...) {
        m_uiException = true;
    }
}

void MainWindow::OnUnhandledException() {
    // A throw escaped a window-procedure handler: record it and close through the normal path
    // so EndDraw/EndPaint and the engine shutdown still run (UI-15).
    m_uiException = true;
    if (m_hwnd != nullptr && !m_closing) {
        PostMessageW(m_hwnd, WM_CLOSE, 0, 0);
    }
}

void MainWindow::OnSize(int widthPx, int heightPx) {
    HideTooltip();
    m_renderer.OnSize(static_cast<UINT>(std::max(0, widthPx)),
                      static_cast<UINT>(std::max(0, heightPx)));
    ComputeLayout();
    UpdateEditPosition();
    EnsureFocusedRowVisible();
    Invalidate();
}

void MainWindow::OnDpiChanged(UINT newDpi, const RECT& suggestedRect) {
    HideTooltip();
    m_dpi = newDpi == 0 ? 96 : newDpi;
    if (m_tooltip != nullptr) {
        SendMessageW(m_tooltip, TTM_SETMAXTIPWIDTH, 0,
                     static_cast<LPARAM>(theme::Px(640.0f, m_dpi)));
    }
    m_renderer.OnDpiChanged(m_dpi, m_hwnd);
    UpdateEditFont();
    RebuildEditBrush();

    int minimumWidth = 0;
    int minimumHeight = 0;
    MinimumWindowSize(m_hwnd, m_dpi, minimumWidth, minimumHeight);

    int width = suggestedRect.right - suggestedRect.left;
    int height = suggestedRect.bottom - suggestedRect.top;
    if (width <= 0 || height <= 0) {
        // DWM had no usable suggestion: keep the 1120x760 DIP design at the new scale.
        width = static_cast<int>(std::lround(theme::DipToPx(1120.0f, m_dpi)));
        height = static_cast<int>(std::lround(theme::DipToPx(760.0f, m_dpi)));
    }
    width = std::max(width, minimumWidth);
    height = std::max(height, minimumHeight);

    RECT workArea{};
    const bool haveWorkArea = GetWindowWorkArea(m_hwnd, workArea);
    const int workLeft = static_cast<int>(workArea.left);
    const int workTop = static_cast<int>(workArea.top);
    const int workRight = static_cast<int>(workArea.right);
    const int workBottom = static_cast<int>(workArea.bottom);
    if (haveWorkArea) {
        width = std::min(width, workRight - workLeft);
        height = std::min(height, workBottom - workTop);
    }
    int left = suggestedRect.left;
    int top = suggestedRect.top;
    if (haveWorkArea) {
        left = std::clamp(left, workLeft, std::max(workLeft, workRight - width));
        top = std::clamp(top, workTop, std::max(workTop, workBottom - height));
    }
    SetWindowPos(m_hwnd, nullptr, left, top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);

    ComputeLayout();
    UpdateEditPosition();
    EnsureFocusedRowVisible();
    Invalidate();
}

void MainWindow::ApplySettingsToUi() {
    m_workerSetting = std::clamp(m_settings.workers, 0, static_cast<int>(theme::kStepperMax));
    m_options.workers = m_workerSetting;
    m_options.bufferBytes = static_cast<size_t>(m_settings.bufferBytes);
    m_options.smallFileBytes = static_cast<size_t>(m_settings.smallFileBytes);
    m_options.verify = m_settings.verifyByDefault;
    m_options.preserveTimestamps = m_settings.preserveTimestamps;
    m_options.preserveAttributes = m_settings.preserveAttributes;
    m_options.preserveAcl = m_settings.preserveAcl;
    m_options.preserveOwner = m_settings.preserveOwner;
    m_options.conflict = m_settings.defaultConflictPolicy;
    switch (m_settings.defaultConflictPolicy) {
    case ConflictPolicy::Skip: m_policyIndex = 1; break;
    case ConflictPolicy::Rename: m_policyIndex = 2; break;
    case ConflictPolicy::Ask:  // Ask has no prompt UI yet; the engine policy UI shows Overwrite.
    case ConflictPolicy::Overwrite:
    default: m_policyIndex = 0; break;
    }
}

void MainWindow::OpenSettings() {
    HideTooltip();
    if (m_selfTestMode) {
        return;
    }
    if (m_settingsOpen) {
        return;
    }
    if (m_running) {
        ShowInfo(L"Finish or cancel the current operation before changing settings.");
        return;
    }
    Settings updated = m_settings;
    m_settingsOpen = true;
    const bool saved = SettingsDialog::Show(m_hwnd, m_instance, updated);
    m_settingsOpen = false;
    if (!saved) {
        return;
    }
    std::wstring error;
    if (!updated.Save(&error)) {
        ShowInfo(error.empty() ? L"Settings could not be saved." : error.c_str());
        return;
    }
    m_settings = updated;
    ApplySettingsToUi();
    UpdateTrayText();
    ComputeLayout();
    UpdateEditPosition();
    Invalidate();
}

void MainWindow::ShowFromTray() {
    if (m_hwnd == nullptr) {
        return;
    }
    m_trayHidden = false;
    ShowWindow(m_hwnd, SW_SHOW);
    ShowWindow(m_hwnd, SW_RESTORE);
    SetForegroundWindow(m_hwnd);
    Invalidate();
}

void MainWindow::HideToTray() {
    if (m_hwnd == nullptr || m_trayAvailable == false) {
        return;
    }
    ShowWindow(m_hwnd, SW_HIDE);
    m_trayHidden = true;
    UpdateTrayText();
}

void MainWindow::UpdateTrayText() {
    if (m_trayAvailable == false || m_appIcon == nullptr) {
        return;
    }
    const ULONGLONG now = GetTickCount64();
    if (m_running && now - m_lastTrayUpdateTick < 250) {
        return; // coalesce the <=20 Hz progress stream
    }
    m_lastTrayUpdateTick = now;

    std::wstring tooltip = L"SuperCopy";
    if (m_running) {
        double fraction = 0.0;
        if (m_progress.totalBytes > 0) {
            fraction = static_cast<double>(m_progress.completedBytes) /
                       static_cast<double>(m_progress.totalBytes);
        } else if (m_progress.totalFiles > 0) {
            fraction = static_cast<double>(m_progress.completedFiles) /
                       static_cast<double>(m_progress.totalFiles);
        }
        fraction = std::clamp(fraction, 0.0, 1.0);
        const int percent = static_cast<int>(std::lround(fraction * 100.0));
        tooltip += L" - ";
        tooltip += EngineStateText(m_engineState);
        tooltip += L" - ";
        tooltip += std::to_wstring(percent);
        tooltip += L"%";
        if (m_progress.currentSpeedBps > 0.0) {
            tooltip += L" - ";
            tooltip += FormatSpeed(m_progress.currentSpeedBps);
        }
        if (m_engine && m_engine->IsPaused()) {
            tooltip += L" (paused)";
        }
    } else {
        tooltip += L" - Ready";
    }
    m_tray.Update(m_appIcon, tooltip);
}

void MainWindow::OnTrayMenuCommand(UINT command) {
    // Tray commands are dispatched from the modal settings loop too; never nest dialogs, never
    // destroy the owner under the modal dialog (PH2-6).
    if (m_settingsOpen) {
        return;
    }
    switch (command) {
    case TrayIcon::kMenuOpen:
        ShowFromTray();
        break;
    case TrayIcon::kMenuPauseResume:
        if (m_running) {
            if (m_engine && m_engine->IsPaused()) {
                ResumeOperation();
            } else {
                PauseOperation();
            }
        }
        break;
    case TrayIcon::kMenuCancel:
        CancelOperation();
        break;
    case TrayIcon::kMenuSettings:
        ShowFromTray();
        OpenSettings();
        break;
    case TrayIcon::kMenuCheckUpdates:
        CheckForUpdates(true);
        break;
    case TrayIcon::kMenuExit:
        ExitApplication();
        break;
    default:
        break;
    }
    UpdateTrayText();
}

void MainWindow::OnTaskbarCreated() {
    // Explorer restarted and dropped every notification icon. Add() forces a real NIM_ADD.
    m_trayAvailable = m_tray.ReAdd(m_hwnd, m_appIcon, L"SuperCopy - Ready");
    if (m_trayAvailable) {
        UpdateTrayText();
    } else {
        m_resultText = L"Tray icon unavailable";
        if (m_trayHidden) {
            m_trayHidden = false;
            ShowFromTray();
        }
    }
    Invalidate();
}

void MainWindow::PreloadFromCommandLine(const std::vector<std::wstring>& sources, bool move) {
    m_cliMoveRequested = move;
    m_pendingShellKind = move ? JobKind::Move : JobKind::Copy;
    if (sources.empty()) {
        return;
    }
    AddPaths(sources);
    m_shellAutoStartPending = !m_entries.empty();
    if (m_shellAutoStartPending && !m_selfTestMode) {
        // Show the window, then ask for the destination once the message pump runs.
        PostMessageW(m_hwnd, kMessageBeginShellTransfer, 0, 0);
    }
}

void MainWindow::BeginShellTransfer() {
    if (!m_shellAutoStartPending || m_running || m_selfTestMode) {
        m_shellAutoStartPending = false;
        return;
    }
    if (m_entries.empty()) {
        m_shellAutoStartPending = false;
        return;
    }
    if (BrowseDestination()) {
        m_shellAutoStartPending = false;
        StartOperation(m_pendingShellKind);
    } else {
        // Destination picker cancelled: keep the preloaded list for a manual Copy/Move.
        m_shellAutoStartPending = false;
    }
}

void MainWindow::CheckForUpdates(bool manual) {
    if (m_selfTestMode) {
        return;
    }
    if (m_updateRunning.load(std::memory_order_acquire)) {
        if (manual) {
            ShowInfo(L"An update check is already running.");
        }
        return;
    }
    if (m_updateThread.joinable()) {
        // Previous worker finished; drain its state before starting a new one.
        m_updateThread.join();
        m_updateJob.reset();
    }
    if (m_settings.updateFeedUrl.empty()) {
        if (manual) {
            ShowInfo(L"Set an update feed URL in Settings > Advanced first.");
        }
        return;
    }
    m_updateManual = manual;
    auto job = std::make_shared<UpdateJob>();
    job->postTarget.store(m_hwnd, std::memory_order_release);
    m_updateJob = job;
    m_updateRunning.store(true, std::memory_order_release);
    const std::wstring feed = m_settings.updateFeedUrl;
    m_updateThread = std::thread([job, feed]() {
        UpdateInfo info;
        std::wstring error;
        const bool ok = Updater::CheckForUpdate(feed, Updater::GetCurrentVersion(), info, error,
                                                &job->cancel);
        {
            std::lock_guard<std::mutex> lock(job->mutex);
            job->info = info;
            job->ok = ok;
            job->error = error;
            job->done = true;
        }
        const HWND target = job->postTarget.load(std::memory_order_acquire);
        if (target != nullptr) {
            PostMessageW(target, kMessageUpdateResult, 0, 0);
        }
    });
}

void MainWindow::OnUpdateResult() {
    std::shared_ptr<UpdateJob> job = m_updateJob;
    if (!job) {
        return;
    }
    UpdateInfo info;
    bool ok = false;
    std::wstring error;
    {
        std::lock_guard<std::mutex> lock(job->mutex);
        if (!job->done || job->consumed) {
            return;
        }
        job->consumed = true;
        info = job->info;
        ok = job->ok;
        error = job->error;
    }
    m_updateRunning.store(false, std::memory_order_release);
    const bool manual = m_updateManual;
    if (!ok) {
        if (manual && !error.empty()) {
            ShowInfo(error.c_str());
        }
        return;
    }
    if (info.available) {
        std::wstring text = L"v" + info.latestVersion + L" is available.";
        if (!info.assetName.empty()) {
            text += L"\n" + info.assetName;
        }
        if (m_trayAvailable) {
            (void)m_tray.ShowBalloon(L"SuperCopy update", info.latestVersion + L" is available",
                                      false);
        }
        m_resultText = L"Update available: v" + info.latestVersion;
        if (manual) {
            ShowInfo(text.c_str());
        }
        Invalidate();
    } else if (manual) {
        ShowInfo(L"SuperCopy is up to date.");
    }
}

void MainWindow::OnTrayMessage(LPARAM lParam) {
    const UINT event = static_cast<UINT>(lParam) & 0xFFFFu;
    if (event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK) {
        ShowFromTray();
        return;
    }
    if (event == WM_RBUTTONUP || event == WM_CONTEXTMENU) {
        HideTooltip();
        OnTrayMenuCommand(m_tray.ShowContextMenu(m_hwnd, m_running, m_paused));
    }
}

int MainWindow::ShowCloseWhileRunningDialog() {
    HideTooltip();
    const bool canMinimize = m_trayAvailable;
    TASKDIALOG_BUTTON buttons[3]{};
    UINT buttonCount = 0;
    if (canMinimize) {
        buttons[buttonCount].nButtonID = 100;
        buttons[buttonCount].pszButtonText = L"Minimize to Tray";
        ++buttonCount;
    }
    buttons[buttonCount].nButtonID = 101;
    buttons[buttonCount].pszButtonText = L"Cancel && Exit";
    ++buttonCount;
    buttons[buttonCount].nButtonID = 102;
    buttons[buttonCount].pszButtonText = L"Abort";
    ++buttonCount;

    TASKDIALOGCONFIG config{};
    config.cbSize = sizeof(TASKDIALOGCONFIG);
    config.hwndParent = m_hwnd;
    config.hInstance = m_instance;
    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
    config.pszWindowTitle = L"SuperCopy";
    // No icon: TaskDialog icons can play the Windows notification sound (PH2-2).
    config.pszMainIcon = nullptr;
    config.pszMainInstruction = L"A transfer is still running";
    config.pszContent =
        L"Choose what to do with the in-flight copy/move operation. Nothing is lost silently.";
    config.pButtons = buttons;
    config.cButtons = buttonCount;
    // Default to the non-destructive choice: Abort keeps the transfer running (PH2-8).
    config.nDefaultButton = 102;

    int pressed = 0;
    const HRESULT result = TaskDialogIndirect(&config, &pressed, nullptr, nullptr);
    if (SUCCEEDED(result)) {
        if (pressed == 100) {
            return 0; // minimize to tray
        }
        if (pressed == 101) {
            return 1; // cancel and exit
        }
        return 2; // abort / dismissed
    }

    // Fallback for systems where common-controls v6 activation is unavailable.
    const int answer = MessageBoxW(
        m_hwnd,
        L"A transfer is still running.\n\nYes = Minimize to tray\nNo = Cancel and exit\n"
        L"Cancel = Abort (keep running)",
        L"SuperCopy", MB_YESNOCANCEL | MB_DEFBUTTON3);
    if (answer == IDYES) {
        return 0;
    }
    if (answer == IDNO) {
        return 1;
    }
    return 2;
}

void MainWindow::ExitApplication() {
    m_exitRequested = true;
    if (m_hwnd != nullptr) {
        SendMessageW(m_hwnd, WM_CLOSE, 0, 0);
    }
}

void MainWindow::OnClose() {
    HideTooltip();
    if (m_closing) {
        return;
    }
    if (m_settingsOpen) {
        // Never destroy the owner of the modal settings dialog (PH2-6).
        return;
    }

    const bool exitRequested = m_exitRequested;
    m_exitRequested = false;

    if (m_running) {
        // The close-guard dialog must not be parented to a hidden tray window (PH2-7).
        if (m_trayHidden) {
            ShowFromTray();
        }
        m_closing = true;
        const int action = m_selfTestMode ? 1 : ShowCloseWhileRunningDialog();
        if (action == 0) {
            m_closing = false;
            if (m_trayAvailable) {
                HideToTray();
            }
            return;
        }
        if (action == 2) {
            m_closing = false;
            return;
        }
        m_engine->Cancel();
    } else {
        // DESIGN section 11: close-to-tray is optional and must not hijack an explicit Exit.
        if (m_settings.closeToTray && m_trayAvailable && !exitRequested && !m_selfTestMode) {
            HideToTray();
            return;
        }
        m_closing = true;
    }

    StopEngineBounded();
    DestroyWindow(m_hwnd);
}

void MainWindow::OnDropFiles(HDROP drop) {
    HideTooltip();
    if (m_running) {
        DragFinish(drop);
        return;
    }
    const UINT count = DragQueryFileW(drop, 0xFFFFFFFFu, nullptr, 0);
    std::vector<std::wstring> paths;
    paths.reserve(count);
    for (UINT index = 0; index < count; ++index) {
        const UINT length = DragQueryFileW(drop, index, nullptr, 0);
        if (length == 0) {
            continue;
        }
        std::vector<wchar_t> buffer(static_cast<size_t>(length) + 1, L'\0');
        if (DragQueryFileW(drop, index, buffer.data(), length + 1) > 0) {
            paths.emplace_back(buffer.data());
        }
    }
    DragFinish(drop);
    AddPaths(paths);
}

void MainWindow::OnEditDrop(HDROP drop) {
    if (drop == nullptr) {
        return;
    }
    if (m_running) {
        DragFinish(drop);
        return;
    }
    const UINT count = DragQueryFileW(drop, 0xFFFFFFFFu, nullptr, 0);
    for (UINT index = 0; index < count; ++index) {
        const UINT length = DragQueryFileW(drop, index, nullptr, 0);
        if (length == 0) {
            continue;
        }
        std::vector<wchar_t> buffer(static_cast<size_t>(length) + 1, L'\0');
        if (DragQueryFileW(drop, index, buffer.data(), length + 1) == 0) {
            continue;
        }
        const std::wstring path = PathUtils::NormalizePath(std::wstring(buffer.data()));
        if (path.empty() || !PathUtils::DirectoryExists(path)) {
            continue;
        }
        SetWindowTextW(m_edit, path.c_str());
        m_destination = path;
        m_destinationInvalid = false;
        Invalidate();
        break;
    }
    DragFinish(drop);
}

void MainWindow::OnLeftButtonDown(POINT pixel) {
    HideTooltip();
    ComputeLayout();
    const HitResult hit = HitTest(pixel);

    // Mouse input hides the keyboard focus ring; the clicked control becomes the focus target
    // (contract 5.3). Disabled/hidden controls are not hit targets (HitTest returns None).
    m_focusVisible = false;
    if (hit.hit != UiHit::None && hit.hit != UiHit::List) {
        m_focused = hit.hit;
    }
    if (hit.hit == UiHit::DestinationField) {
        m_focused = UiHit::DestinationField;
        SetFocus(m_edit);
        Invalidate();
        return;
    }
    SetFocus(m_hwnd);

    m_pressed = hit.hit;
    if (m_pressed != UiHit::None) {
        SetCapture(m_hwnd);
    }
    if (hit.hit == UiHit::List && hit.row >= 0) {
        m_focusedRow = hit.row;
        SelectRow(hit.row, (GetKeyState(VK_CONTROL) & 0x8000) != 0,
                  (GetKeyState(VK_SHIFT) & 0x8000) != 0);
    }
    Invalidate();
}

void MainWindow::OnLeftButtonUp(POINT pixel) {
    // Capture the pressed target before ReleaseCapture: releasing sends WM_CAPTURECHANGED,
    // whose handler clears m_pressed synchronously.
    const UiHit pressed = m_pressed;
    m_pressed = UiHit::None;
    if (GetCapture() == m_hwnd) {
        ReleaseCapture();
    }
    if (pressed == UiHit::None) {
        Invalidate();
        return;
    }
    ComputeLayout();
    const HitResult hit = HitTest(pixel);
    if (hit.hit == pressed) {
        ActivateHit(hit.hit, hit.row, false);
    }
    Invalidate();
}

void MainWindow::OnMouseMove(POINT pixel) {
    ComputeLayout();
    const HitResult hit = HitTest(pixel);
    const bool changed =
        hit.hit != m_hovered || (hit.hit == UiHit::List && hit.row != m_hoveredRow);
    m_hovered = hit.hit;
    m_hoveredRow = hit.hit == UiHit::List ? hit.row : -1;
    if (changed) {
        Invalidate();
    }
    if (!m_mouseTracking) {
        TRACKMOUSEEVENT track{};
        track.cbSize = sizeof(track);
        track.dwFlags = TME_LEAVE;
        track.hwndTrack = m_hwnd;
        m_mouseTracking = TrackMouseEvent(&track) != FALSE;
    }
    UpdateTooltip(pixel);
}

void MainWindow::OnMouseLeave() {
    HideTooltip();
    m_mouseTracking = false;
    if (m_hovered != UiHit::None || m_hoveredRow >= 0) {
        m_hovered = UiHit::None;
        m_hoveredRow = -1;
        Invalidate();
    }
}

void MainWindow::CreateTooltip() {
    if (m_tooltip != nullptr) {
        return;
    }
    m_tooltip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, nullptr,
                                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, CW_USEDEFAULT,
                                CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, m_hwnd, nullptr,
                                m_instance, nullptr);
    if (m_tooltip == nullptr) {
        return;
    }
    TOOLINFOW tool{};
    tool.cbSize = sizeof(tool);
    tool.uFlags = TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE;
    tool.hwnd = m_hwnd;
    tool.uId = reinterpret_cast<UINT_PTR>(m_hwnd);
    tool.lpszText = const_cast<LPWSTR>(L"");
    m_tooltipToolAdded =
        SendMessageW(m_tooltip, TTM_ADDTOOLW, 0, reinterpret_cast<LPARAM>(&tool)) != FALSE;
    SendMessageW(m_tooltip, TTM_SETMAXTIPWIDTH, 0,
                 static_cast<LPARAM>(theme::Px(640.0f, m_dpi)));
    SendMessageW(m_tooltip, TTM_SETDELAYTIME, TTDT_INITIAL, MAKELPARAM(300, 0));
    SendMessageW(m_tooltip, TTM_SETDELAYTIME, TTDT_AUTOPOP, MAKELPARAM(20000, 0));
}

void MainWindow::HideTooltip() {
    if (m_tooltip != nullptr && m_tooltipVisible && m_tooltipToolAdded) {
        TOOLINFOW tool{};
        tool.cbSize = sizeof(tool);
        tool.uFlags = TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE;
        tool.hwnd = m_hwnd;
        tool.uId = reinterpret_cast<UINT_PTR>(m_hwnd);
        SendMessageW(m_tooltip, TTM_TRACKACTIVATE, FALSE, reinterpret_cast<LPARAM>(&tool));
    }
    m_tooltipVisible = false;
}

bool MainWindow::TooltipAllowed() const {
    return m_tooltip != nullptr && m_tooltipToolAdded && !m_settingsOpen && !m_closing &&
           m_pressed == UiHit::None && IsWindowEnabled(m_hwnd) != FALSE;
}

D2D1_RECT_F MainWindow::SummaryRectDip() const {
    if (RectIsEmpty(m_layout.commandRow) ||
        theme::Width(m_layout.commandRow) < theme::kCommandRowSummaryMinWidth) {
        return D2D1_RECT_F{};
    }
    const float top = m_layout.commandRow.top +
                      (theme::Height(m_layout.commandRow) - theme::kTextCaption.lineHeight) *
                          0.5f;
    return theme::Rect(m_layout.clearButton.right + theme::kSpace4, top,
                       m_layout.commandRow.right, top + theme::kTextCaption.lineHeight);
}

void MainWindow::UpdateTooltip(POINT pixel) {
    m_lastMousePixel = pixel;
    if (!TooltipAllowed()) {
        HideTooltip();
        return;
    }
    ComputeLayout();
    UpdateTooltipForLayout(pixel);
}

void MainWindow::UpdateTooltipForLayout(POINT pixel) {
    m_lastMousePixel = pixel;
    const D2D1_POINT_2F dip = m_renderer.PixelToDip(pixel);

    std::wstring measureText;
    std::wstring displayText;
    float available = 0.0f;
    bool caption = false;
    bool hasTarget = false;

    if (m_hovered == UiHit::List && m_hoveredRow >= 0 &&
        m_hoveredRow < static_cast<int>(m_entries.size()) &&
        !RectIsEmpty(m_layout.listHeaderName)) {
        RowView row;
        GetRow(static_cast<size_t>(m_hoveredRow), row);
        measureText = row.name;
        displayText = row.fullPath.empty() ? row.name : row.fullPath;
        // The renderer starts the Name text after the 12-DIP glyph.
        available = theme::Width(m_layout.listHeaderName) - theme::kGlyphSize;
        caption = false;
        hasTarget = available > 8.0f && !measureText.empty();
    } else {
        const D2D1_RECT_F summary = SummaryRectDip();
        if (!RectIsEmpty(summary) && Contains(summary, dip.x, dip.y)) {
            measureText = SelectionSummary();
            displayText = measureText;
            available = theme::Width(summary);
            caption = true;
            hasTarget = available > 8.0f && !measureText.empty();
        } else if (!RectIsEmpty(m_layout.detailText) &&
                   Contains(m_layout.detailText, dip.x, dip.y)) {
            measureText = ProgressDetailForModel(theme::Width(m_layout.stateText));
            displayText = measureText;
            available = theme::Width(m_layout.detailText);
            caption = true;
            hasTarget = available > 8.0f && !measureText.empty();
        }
    }

    // Measurement is cached by (text, available width, style) so mouse moves do not rebuild a
    // DirectWrite layout unless the hovered content or the layout actually changed.
    if (!hasTarget) {
        m_tooltipMeasured = false;
        HideTooltip();
        return;
    }
    const bool needMeasure =
        !m_tooltipMeasured || measureText != m_tooltipMeasure ||
        std::fabs(available - m_tooltipAvailable) > 0.5f || caption != m_tooltipCaption;
    if (needMeasure) {
        float natural = 0.0f;
        m_tooltipMeasured = m_renderer.MeasureTextWidth(measureText, caption, natural);
        m_tooltipTruncated = m_tooltipMeasured && natural > available + 0.5f;
        m_tooltipMeasure = measureText;
        m_tooltipAvailable = available;
        m_tooltipCaption = caption;
    }
    if (!m_tooltipMeasured || !m_tooltipTruncated || displayText.empty()) {
        HideTooltip();
        return;
    }

    m_tooltipText = displayText;
    POINT screen = pixel;
    ClientToScreen(m_hwnd, &screen);
    const int offsetX = theme::Px(16.0f, m_dpi);
    const int offsetY = theme::Px(20.0f, m_dpi);
    TOOLINFOW tool{};
    tool.cbSize = sizeof(tool);
    tool.uFlags = TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE;
    tool.hwnd = m_hwnd;
    tool.uId = reinterpret_cast<UINT_PTR>(m_hwnd);
    tool.lpszText = m_tooltipText.data();
    SendMessageW(m_tooltip, TTM_UPDATETIPTEXTW, 0, reinterpret_cast<LPARAM>(&tool));
    SendMessageW(m_tooltip, TTM_TRACKPOSITION, 0,
                 MAKELPARAM(screen.x + offsetX, screen.y + offsetY));
    // Re-activate only when the tracking tooltip is not currently visible (for example after
    // its auto-pop delay): updating an active tracking tooltip on every mouse move would flicker.
    if (!m_tooltipVisible || IsWindowVisible(m_tooltip) == FALSE) {
        SendMessageW(m_tooltip, TTM_TRACKACTIVATE, TRUE, reinterpret_cast<LPARAM>(&tool));
    }
    m_tooltipVisible = true;
}

void MainWindow::RefreshTooltip() {
    if (m_tooltipVisible) {
        UpdateTooltip(m_lastMousePixel);
    }
}

void MainWindow::OnMouseWheel(POINT pixel, int wheelDelta) {
    HideTooltip();
    ComputeLayout();
    const D2D1_POINT_2F dip = m_renderer.PixelToDip(pixel);
    const int steps = wheelDelta / WHEEL_DELTA;
    if (steps == 0) {
        return;
    }

    // Compact-mode options rail scrolls by 48 DIP (contract 3.9).
    if (!RectIsEmpty(m_layout.optionsRail) &&
        Contains(m_layout.optionsRail, dip.x, dip.y)) {
        const float contentBottom = std::max({ m_layout.railTransfer.bottom,
                                               m_layout.railOptions.bottom,
                                               m_layout.railPerformance.bottom });
        const float contentHeight = contentBottom - m_layout.optionsRail.top;
        const float viewportHeight = theme::Height(m_layout.optionsRail);
        if (contentHeight > viewportHeight) {
            ScrollRailTo(m_railScrollOffset - static_cast<float>(steps) * 48.0f);
            return;
        }
    }

    if (!RectIsEmpty(m_layout.listFrame) && Contains(m_layout.listFrame, dip.x, dip.y)) {
        ScrollTo(m_scrollOffset - steps * 3);
    }
}

bool MainWindow::HandleShortcut(WPARAM key) {
    const bool control = (GetKeyState(VK_CONTROL) & 0x8000) != 0;
    if (!control) {
        return false;
    }
    if (key == L'O') {
        m_focusVisible = true;
        Invalidate();
        if (!m_running) {
            if ((GetKeyState(VK_SHIFT) & 0x8000) != 0) {
                AddFolderDialog();
            } else {
                AddFilesDialog();
            }
        }
        return true;
    }
    if (key == VK_OEM_COMMA) {
        m_focusVisible = true;
        Invalidate();
        OpenSettings();
        return true;
    }
    return false;
}

bool MainWindow::OnEditKeyDown(WPARAM key) {
    // Any key input shows the keyboard focus treatment (contract 5.3). The native EDIT keeps
    // caret/IME for every key that is not a shortcut or focus move.
    m_focusVisible = true;
    Invalidate();
    if (key == VK_TAB) {
        MoveFocus((GetKeyState(VK_SHIFT) & 0x8000) == 0);
        return true;
    }
    if (key == VK_ESCAPE) {
        return true; // Escape never cancels a running copy (contract 5.3)
    }
    return HandleShortcut(key);
}

void MainWindow::OnEditFocusChanged(bool focused) {
    HideTooltip();
    if (focused) {
        m_focused = UiHit::DestinationField;
        m_focusVisible = true;
    } else if (m_focused == UiHit::DestinationField) {
        m_focusVisible = false;
    }
    Invalidate();
}

LRESULT CALLBACK MainWindow::EditSubclassProc(HWND hwnd, UINT message, WPARAM wParam,
                                              LPARAM lParam, UINT_PTR /*subclassId*/,
                                              DWORD_PTR refData) {
    auto* self = reinterpret_cast<MainWindow*>(refData);
    if (self != nullptr) {
        switch (message) {
        case WM_KEYDOWN:
            if (self->OnEditKeyDown(wParam)) {
                return 0;
            }
            break;
        case WM_DROPFILES:
            // A drop on the destination field fills the destination (contract 3.4); the main
            // window keeps its existing drop behaviour (add sources).
            self->OnEditDrop(reinterpret_cast<HDROP>(wParam));
            return 0;
        case WM_LBUTTONDOWN:
            self->m_focused = UiHit::DestinationField;
            self->m_focusVisible = true;
            self->Invalidate();
            break;
        case WM_SETFOCUS:
            self->OnEditFocusChanged(true);
            break;
        case WM_KILLFOCUS:
            self->OnEditFocusChanged(false);
            break;
        default:
            break;
        }
    }
    return DefSubclassProc(hwnd, message, wParam, lParam);
}

int MainWindow::BuildFocusOrder(UiHit* out, int capacity) const {
    if (out == nullptr || capacity <= 0) {
        return 0;
    }
    int count = 0;
    const auto add = [&out, &count, capacity](UiHit hit) {
        if (count < capacity) {
            out[count++] = hit;
        }
    };

    if (!m_running) {
        add(UiHit::AddFiles);
        add(UiHit::AddFolder);
        if (AnySelected()) {
            add(UiHit::Remove);
        }
        if (!m_entries.empty()) {
            add(UiHit::Clear);
        }
        // Empty-state buttons exist only while the list is empty (contract 3.8).
        if (m_entries.empty() && !RectIsEmpty(m_layout.emptyAddFiles)) {
            add(UiHit::EmptyAddFiles);
        }
        if (m_entries.empty() && !RectIsEmpty(m_layout.emptyAddFolder)) {
            add(UiHit::EmptyAddFolder);
        }
    }
    add(UiHit::SourceField);
    if (!m_running) {
        add(UiHit::DestinationField);
        add(UiHit::Browse);
        if (!RectIsEmpty(m_layout.optionsRail)) {
            add(UiHit::RailModeCopy);
            add(UiHit::RailPolicyOverwrite);
            add(UiHit::RailVerify);
            add(UiHit::RailTimestamps);
            add(UiHit::RailAttributes);
            add(UiHit::RailAcl);
            add(UiHit::RailWorkersMinus);
            add(UiHit::RailWorkersPlus);
        }
    }
    // An empty list has no row to draw a focus ring on, so it is not a focus stop (5.3).
    if (!m_entries.empty()) {
        add(UiHit::List);
    }
    if (m_running) {
        add(m_paused ? UiHit::Resume : UiHit::Pause);
        add(UiHit::Cancel);
    } else if (!m_entries.empty() && !TrimCopy(m_destination).empty() &&
               !m_destinationInvalid && m_destinationError.empty()) {
        add(UiHit::Copy);
        add(UiHit::Move);
    }
    return count;
}

int MainWindow::FocusIndex(UiHit* order, int count, UiHit hit) const {
    if (order == nullptr) {
        return -1;
    }
    if (hit == UiHit::RailModeMove) {
        hit = UiHit::RailModeCopy;
    } else if (hit == UiHit::RailPolicySkip || hit == UiHit::RailPolicyRename) {
        hit = UiHit::RailPolicyOverwrite;
    }
    for (int index = 0; index < count; ++index) {
        if (order[index] == hit) {
            return index;
        }
    }
    return -1;
}

void MainWindow::MoveFocus(bool forward) {
    UiHit order[24]{};
    const int count = BuildFocusOrder(order, 24);
    if (count <= 0) {
        return;
    }
    int index = FocusIndex(order, count, m_focused);
    if (index < 0) {
        index = forward ? -1 : 0;
    }
    index = forward ? (index + 1) % count : (index - 1 + count) % count;
    FocusHit(order[index]);
}

void MainWindow::FocusHit(UiHit hit) {
    if (hit == UiHit::None) {
        return;
    }
    m_focused = hit;
    m_focusVisible = true;

    // Compact-mode rail: scroll the focused control into the viewport so its 2+1-DIP focus
    // ring is actually visible (contract 3.9 / 5.3).
    if (!RectIsEmpty(m_layout.optionsRail)) {
        const D2D1_RECT_F* railRect = nullptr;
        if (hit == UiHit::RailModeCopy || hit == UiHit::RailModeMove) {
            railRect = &m_layout.railMode;
        } else if (hit == UiHit::RailPolicyOverwrite || hit == UiHit::RailPolicySkip ||
                   hit == UiHit::RailPolicyRename) {
            railRect = &m_layout.railPolicy;
        } else if (hit == UiHit::RailVerify) {
            railRect = &m_layout.railVerify;
        } else if (hit == UiHit::RailTimestamps) {
            railRect = &m_layout.railTimestamps;
        } else if (hit == UiHit::RailAttributes) {
            railRect = &m_layout.railAttributes;
        } else if (hit == UiHit::RailAcl) {
            railRect = &m_layout.railAcl;
        } else if (hit == UiHit::RailWorkersMinus) {
            railRect = &m_layout.railWorkersMinus;
        } else if (hit == UiHit::RailWorkersPlus) {
            railRect = &m_layout.railWorkersPlus;
        }
        if (railRect != nullptr && !RectIsEmpty(*railRect)) {
            const float contentBottom = std::max({ m_layout.railTransfer.bottom,
                                                   m_layout.railOptions.bottom,
                                                   m_layout.railPerformance.bottom });
            const float viewport = theme::Height(m_layout.optionsRail);
            const float maximum =
                std::max(0.0f, contentBottom - m_layout.optionsRail.top - viewport);
            const float top = railRect->top - m_layout.optionsRail.top;
            const float bottom = railRect->bottom - m_layout.optionsRail.top;
            if (top < m_railScrollOffset) {
                m_railScrollOffset = top;
            } else if (bottom > m_railScrollOffset + viewport) {
                m_railScrollOffset = bottom - viewport;
            }
            m_railScrollOffset = std::clamp(m_railScrollOffset, 0.0f, maximum);
        }
    }

    if (hit == UiHit::DestinationField) {
        SetFocus(m_edit);
    } else {
        if (GetFocus() != m_hwnd) {
            SetFocus(m_hwnd);
        }
        if (hit == UiHit::List) {
            if (m_focusedRow < 0 || m_focusedRow >= static_cast<int>(m_entries.size())) {
                m_focusedRow = m_entries.empty() ? -1 : 0;
                for (size_t index = 0; index < m_entries.size(); ++index) {
                    if (m_entries[index].selected) {
                        m_focusedRow = static_cast<int>(index);
                        break;
                    }
                }
            }
            EnsureFocusedRowVisible();
        }
    }
    Invalidate();
}

void MainWindow::ActivateHit(UiHit hit, int row, bool keyboard) {
    if (hit == UiHit::None) {
        return;
    }
    if (keyboard) {
        m_focusVisible = true;
    }
    if (hit == UiHit::List) {
        if (row >= 0) {
            m_focusedRow = row;
            SelectRow(row, (GetKeyState(VK_CONTROL) & 0x8000) != 0,
                      (GetKeyState(VK_SHIFT) & 0x8000) != 0);
        }
        return;
    }
    if (m_running) {
        switch (hit) {
        case UiHit::Pause: PauseOperation(); break;
        case UiHit::Resume: ResumeOperation(); break;
        case UiHit::Cancel: CancelOperation(); break;
        default: break;
        }
        return;
    }

    switch (hit) {
    case UiHit::AddFiles: AddFilesDialog(); break;
    case UiHit::AddFolder: AddFolderDialog(); break;
    case UiHit::Remove: RemoveSelected(); break;
    case UiHit::Clear: ClearEntries(); break;
    case UiHit::Browse: BrowseDestination(); break;
    case UiHit::Copy:
        m_modeIndex = 0;
        StartOperation(JobKind::Copy);
        break;
    case UiHit::Move:
        m_modeIndex = 1;
        StartOperation(JobKind::Move);
        break;
    case UiHit::RailModeCopy:
        m_modeIndex = 0;
        m_focused = UiHit::RailModeCopy;
        Invalidate();
        break;
    case UiHit::RailModeMove:
        m_modeIndex = 1;
        m_focused = UiHit::RailModeMove;
        Invalidate();
        break;
    case UiHit::RailPolicyOverwrite:
        m_policyIndex = 0;
        m_focused = UiHit::RailPolicyOverwrite;
        Invalidate();
        break;
    case UiHit::RailPolicySkip:
        m_policyIndex = 1;
        m_focused = UiHit::RailPolicySkip;
        Invalidate();
        break;
    case UiHit::RailPolicyRename:
        m_policyIndex = 2;
        m_focused = UiHit::RailPolicyRename;
        Invalidate();
        break;
    case UiHit::RailVerify:
        m_options.verify = !m_options.verify;
        m_focused = UiHit::RailVerify;
        Invalidate();
        break;
    case UiHit::RailTimestamps:
        m_options.preserveTimestamps = !m_options.preserveTimestamps;
        m_focused = UiHit::RailTimestamps;
        Invalidate();
        break;
    case UiHit::RailAttributes:
        m_options.preserveAttributes = !m_options.preserveAttributes;
        m_focused = UiHit::RailAttributes;
        Invalidate();
        break;
    case UiHit::RailAcl:
        m_options.preserveAcl = !m_options.preserveAcl;
        m_focused = UiHit::RailAcl;
        Invalidate();
        break;
    case UiHit::RailWorkersMinus:
        m_focused = UiHit::RailWorkersMinus;
        AdjustWorkers(-1);
        break;
    case UiHit::RailWorkersPlus:
        m_focused = UiHit::RailWorkersPlus;
        AdjustWorkers(1);
        break;
    case UiHit::SourceField:
        m_focused = UiHit::SourceField;
        Invalidate();
        break;
    case UiHit::DestinationField:
        m_focused = UiHit::DestinationField;
        SetFocus(m_edit);
        Invalidate();
        break;
    case UiHit::EmptyAddFiles: AddFilesDialog(); break;
    case UiHit::EmptyAddFolder: AddFolderDialog(); break;
    default:
        break;
    }
}

void MainWindow::MoveListFocus(int row, bool extend) {
    if (row < 0 || row >= static_cast<int>(m_entries.size())) {
        return;
    }
    m_focused = UiHit::List;
    m_focusedRow = row;
    m_focusVisible = true;
    SelectRow(row, false, extend);
    EnsureFocusedRowVisible();
    Invalidate();
}

void MainWindow::EnsureFocusedRowVisible() {
    if (m_focusedRow < 0) {
        return;
    }
    const int visible = std::max(1, m_layout.visibleRows);
    if (m_focusedRow < m_scrollOffset) {
        m_scrollOffset = m_focusedRow;
    } else if (m_focusedRow >= m_scrollOffset + visible) {
        m_scrollOffset = m_focusedRow - visible + 1;
    }
}

void MainWindow::SetWorkers(int value) {
    if (m_running) {
        return;
    }
    const int clamped = std::clamp(value, 0, static_cast<int>(theme::kStepperMax));
    if (clamped == m_workerSetting) {
        return;
    }
    m_workerSetting = clamped;
    m_options.workers = clamped;
    Invalidate();
}

void MainWindow::AdjustWorkers(int delta) {
    SetWorkers(m_workerSetting + delta);
}

void MainWindow::ScrollRailTo(float offset) {
    ComputeLayout();
    const float contentBottom = std::max({ m_layout.railTransfer.bottom,
                                           m_layout.railOptions.bottom,
                                           m_layout.railPerformance.bottom });
    const float contentHeight = contentBottom - m_layout.optionsRail.top;
    const float viewportHeight = theme::Height(m_layout.optionsRail);
    const float maximum = std::max(0.0f, contentHeight - viewportHeight);
    const float clamped = std::clamp(offset, 0.0f, maximum);
    if (std::fabs(clamped - m_railScrollOffset) > 0.01f) {
        m_railScrollOffset = clamped;
        Invalidate();
    }
}

void MainWindow::OnKeyDown(WPARAM key) {
    HideTooltip();
    m_focusVisible = true;
    Invalidate();
    if (HandleShortcut(key)) {
        return;
    }
    if (key == VK_TAB) {
        MoveFocus((GetKeyState(VK_SHIFT) & 0x8000) == 0);
        return;
    }
    if (key == VK_ESCAPE) {
        return; // never cancels a running copy (contract 5.3)
    }
    if (key == VK_DELETE) {
        if (m_focused == UiHit::List || m_focused == UiHit::Remove) {
            RemoveSelected();
        }
        return;
    }

    if (m_focused == UiHit::List) {
        if (m_entries.empty()) {
            return;
        }
        const int last = static_cast<int>(m_entries.size()) - 1;
        int current = m_focusedRow;
        if (current < 0 || current > last) {
            current = 0;
            for (size_t index = 0; index < m_entries.size(); ++index) {
                if (m_entries[index].selected) {
                    current = static_cast<int>(index);
                    break;
                }
            }
        }
        const int page = std::max(1, m_layout.visibleRows);
        int target = current;
        if (key == VK_UP) {
            target = std::max(0, current - 1);
        } else if (key == VK_DOWN) {
            target = std::min(last, current + 1);
        } else if (key == VK_HOME) {
            target = 0;
        } else if (key == VK_END) {
            target = last;
        } else if (key == VK_PRIOR) {
            target = std::max(0, current - page);
        } else if (key == VK_NEXT) {
            target = std::min(last, current + page);
        } else {
            return;
        }
        MoveListFocus(target, (GetKeyState(VK_SHIFT) & 0x8000) != 0);
        return;
    }

    if (m_focused == UiHit::RailModeCopy || m_focused == UiHit::RailModeMove) {
        if (m_running) {
            return;
        }
        if (key == VK_LEFT || key == VK_HOME) {
            ActivateHit(UiHit::RailModeCopy, -1, true);
        } else if (key == VK_RIGHT || key == VK_END) {
            ActivateHit(UiHit::RailModeMove, -1, true);
        } else if (key == VK_SPACE) {
            ActivateHit(m_modeIndex == 1 ? UiHit::RailModeMove : UiHit::RailModeCopy, -1, true);
        }
        return;
    }

    if (m_focused == UiHit::RailPolicyOverwrite || m_focused == UiHit::RailPolicySkip ||
        m_focused == UiHit::RailPolicyRename) {
        if (m_running) {
            return;
        }
        int index = std::clamp(m_policyIndex, 0, 2);
        if (key == VK_LEFT || key == VK_DOWN) {
            index = (index + 2) % 3;
        } else if (key == VK_RIGHT || key == VK_UP) {
            index = (index + 1) % 3;
        } else if (key == VK_HOME) {
            index = 0;
        } else if (key == VK_END) {
            index = 2;
        } else if (key != VK_SPACE) {
            return;
        }
        m_policyIndex = index;
        m_focused = index == 0 ? UiHit::RailPolicyOverwrite
                               : (index == 1 ? UiHit::RailPolicySkip : UiHit::RailPolicyRename);
        Invalidate();
        return;
    }

    if (m_focused == UiHit::RailWorkersMinus || m_focused == UiHit::RailWorkersPlus) {
        if (m_running) {
            return;
        }
        if (key == VK_UP || key == VK_RIGHT) {
            SetWorkers(m_workerSetting + 1);
        } else if (key == VK_DOWN || key == VK_LEFT) {
            SetWorkers(m_workerSetting - 1);
        } else if (key == VK_HOME) {
            SetWorkers(0);
        } else if (key == VK_END) {
            SetWorkers(static_cast<int>(theme::kStepperMax));
        } else if (key == VK_PRIOR) {
            SetWorkers(m_workerSetting + 8);
        } else if (key == VK_NEXT) {
            SetWorkers(m_workerSetting - 8);
        }
        return;
    }

    if (key == VK_SPACE || key == VK_RETURN) {
        if (m_focused == UiHit::SourceField) {
            if (key == VK_RETURN && !m_running) {
                AddFilesDialog();
            }
            return;
        }
        if (m_focused == UiHit::DestinationField) {
            return; // Enter in an EDIT never starts a copy (contract 5.3)
        }
        ActivateHit(m_focused, m_focusedRow, true);
    }
}

void MainWindow::OnCommand(WORD id, WORD notification) {
    if (static_cast<int>(id) == kEditControlId && notification == EN_CHANGE) {
        ReadEditDestination();
        return;
    }
    OnMenuCommand(static_cast<UINT>(id));
}

void MainWindow::OnInitialLayout() {
    HideTooltip();
    const UINT dpi = QueryWindowDpi(m_hwnd);
    if (dpi != 0 && dpi != m_dpi) {
        RECT current{};
        GetWindowRect(m_hwnd, &current);
        OnDpiChanged(dpi, current);
    } else {
        ComputeLayout();
        UpdateEditPosition();
        Invalidate();
    }

    // Optional silent startup update check (never blocks transfers; runs on a worker thread).
    if (!m_startupUpdateCheckDone && m_settings.checkForUpdates &&
        !m_settings.updateFeedUrl.empty() && !m_selfTestMode) {
        m_startupUpdateCheckDone = true;
        CheckForUpdates(false);
    }
}

void MainWindow::OnSettingChange() {
    HideTooltip();
    RefreshAccessibilitySettings();
    const UINT dpi = QueryWindowDpi(m_hwnd);
    if (dpi != 0 && dpi != m_dpi) {
        RECT current{};
        GetWindowRect(m_hwnd, &current);
        OnDpiChanged(dpi, current);
    } else {
        ComputeLayout();
        UpdateEditPosition();
        Invalidate();
    }
}

void MainWindow::CreateMenuBar() {
    if (m_hwnd == nullptr) {
        return;
    }
    HMENU bar = CreateMenu();
    HMENU fileMenu = CreatePopupMenu();
    HMENU toolsMenu = CreatePopupMenu();
    HMENU helpMenu = CreatePopupMenu();
    if (bar == nullptr || fileMenu == nullptr || toolsMenu == nullptr || helpMenu == nullptr) {
        if (bar != nullptr) DestroyMenu(bar);
        if (fileMenu != nullptr) DestroyMenu(fileMenu);
        if (toolsMenu != nullptr) DestroyMenu(toolsMenu);
        if (helpMenu != nullptr) DestroyMenu(helpMenu);
        return;
    }

    AppendMenuW(fileMenu, MF_STRING, kMenuFileAddFiles, L"&Add Files...\tCtrl+O");
    AppendMenuW(fileMenu, MF_STRING, kMenuFileAddFolder, L"Add F&older...\tCtrl+Shift+O");
    AppendMenuW(fileMenu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(fileMenu, MF_STRING, kMenuFileRemove, L"&Remove\tDel");
    AppendMenuW(fileMenu, MF_STRING, kMenuFileClear, L"C&lear");
    AppendMenuW(fileMenu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(fileMenu, MF_STRING, kMenuFileExit, L"E&xit");

    AppendMenuW(toolsMenu, MF_STRING, kMenuToolsSettings, L"&Settings...\tCtrl+,");
    AppendMenuW(toolsMenu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(toolsMenu, MF_STRING, kMenuToolsInstallShell, L"&Install Explorer menu");
    AppendMenuW(toolsMenu, MF_STRING, kMenuToolsRemoveShell, L"&Remove Explorer menu");

    AppendMenuW(helpMenu, MF_STRING, kMenuHelpCheckUpdates, L"Check for &Updates...");
    AppendMenuW(helpMenu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(helpMenu, MF_STRING, kMenuHelpAbout, L"&About SuperCopy...");

    AppendMenuW(bar, MF_POPUP, reinterpret_cast<UINT_PTR>(fileMenu), L"&File");
    AppendMenuW(bar, MF_POPUP, reinterpret_cast<UINT_PTR>(toolsMenu), L"&Tools");
    AppendMenuW(bar, MF_POPUP, reinterpret_cast<UINT_PTR>(helpMenu), L"&Help");

    if (m_menuBar != nullptr) {
        SetMenu(m_hwnd, nullptr);
        DestroyMenu(m_menuBar);
    }
    m_menuBar = bar;
    SetMenu(m_hwnd, bar);
}

void MainWindow::UpdateMenuState() {
    if (m_menuBar == nullptr) {
        return;
    }
    const bool running = m_running;
    const bool anySelected = AnySelected();
    const bool hasEntries = !m_entries.empty();
    const auto enable = [this](UINT command, bool enabled) {
        EnableMenuItem(m_menuBar, command, MF_BYCOMMAND | (enabled ? MF_ENABLED : MF_GRAYED));
    };
    enable(kMenuFileAddFiles, !running);
    enable(kMenuFileAddFolder, !running);
    enable(kMenuFileRemove, !running && anySelected);
    enable(kMenuFileClear, !running && hasEntries);
    enable(kMenuFileExit, true);
    enable(kMenuToolsSettings, true);
    enable(kMenuToolsInstallShell, true);
    enable(kMenuToolsRemoveShell, true);
    enable(kMenuHelpCheckUpdates, true);
    enable(kMenuHelpAbout, true);
    if (m_hwnd != nullptr && IsWindowVisible(m_hwnd) != FALSE) {
        DrawMenuBar(m_hwnd);
    }
}

void MainWindow::OnMenuCommand(UINT command) {
    HideTooltip();
    switch (command) {
    case kMenuFileAddFiles:
        if (!m_running) AddFilesDialog();
        break;
    case kMenuFileAddFolder:
        if (!m_running) AddFolderDialog();
        break;
    case kMenuFileRemove:
        if (!m_running) RemoveSelected();
        break;
    case kMenuFileClear:
        if (!m_running) ClearEntries();
        break;
    case kMenuFileExit:
        ExitApplication();
        break;
    case kMenuToolsSettings:
        OpenSettings();
        break;
    case kMenuToolsInstallShell:
        SetExplorerMenu(true);
        break;
    case kMenuToolsRemoveShell:
        SetExplorerMenu(false);
        break;
    case kMenuHelpCheckUpdates:
        CheckForUpdates(true);
        break;
    case kMenuHelpAbout:
        ShowAbout();
        break;
    default:
        break;
    }
}

void MainWindow::ShowAbout() {
    HideTooltip();
    if (m_selfTestMode || m_hwnd == nullptr) {
        return;
    }
    // Icon-less MB_OK only: no notification icon, no sound (PH2-2 / contract 3.1).
    const std::wstring text = L"SuperCopy " + Updater::GetCurrentVersion() +
                              L"\n\nFast, native file copy and move for Windows.";
    MessageBoxW(m_hwnd, text.c_str(), L"About SuperCopy", MB_OK);
}

void MainWindow::SetExplorerMenu(bool install) {
    HideTooltip();
    if (m_selfTestMode) {
        return;
    }
    std::wstring error;
    const bool ok = install ? ShellIntegration::Install(&error)
                            : ShellIntegration::Uninstall(&error);
    if (!ok) {
        ShowInfo(error.empty()
                     ? (install ? L"The Explorer menu could not be installed."
                                : L"The Explorer menu could not be removed.")
                     : error.c_str());
        return;
    }
    m_resultText = install ? L"Explorer menu installed" : L"Explorer menu removed";
    UpdateTrayText();
    Invalidate();
}

void MainWindow::OnSnapshotProgress() {
    m_progressPosted.store(false, std::memory_order_release);
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        if (m_hasPendingProgress) {
            const bool current = m_pendingProgressGeneration == generation;
            if (current) {
                m_progress = m_pendingProgress;
                m_hasProgress = true;
            }
            m_hasPendingProgress = false;
        }
    }
    if (m_engine) {
        m_paused = m_engine->IsPaused();
    }
    if (m_running) {
        // One coalesced 16 ms transition timer while progress is moving (contract 2.7).
        StartMotion(theme::MotionDuration(m_reducedMotion, theme::kMotionNormalMs));
    } else {
        SnapProgress();
    }
    UpdateTrayText();
    Invalidate();
    RefreshTooltip();
}

void MainWindow::OnSnapshotItem() {
    m_itemsPosted.store(false, std::memory_order_release);
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    std::vector<PendingItemState> items;
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        items.swap(m_pendingItems);
    }
    bool changed = false;
    for (const PendingItemState& pending : items) {
        if (pending.generation != generation) {
            continue; // stale update from a previous run (UI-3)
        }
        const auto found = m_itemStates.find(pending.id);
        const ItemState previous =
            found != m_itemStates.end() ? found->second : ItemState::Pending;
        if (previous == pending.state) {
            continue;
        }
        m_itemStates[pending.id] = pending.state;
        ApplyItemStateToEntry(pending.id, previous, pending.state);
        changed = true;
    }
    if (changed) {
        Invalidate();
        RefreshTooltip();
    }
}

void MainWindow::OnSnapshotState() {
    m_statePosted.store(false, std::memory_order_release);
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    EngineState state = EngineState::Idle;
    bool hasState = false;
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        if (m_hasPendingState) {
            hasState = m_pendingStateGeneration == generation;
            if (hasState) {
                state = m_pendingState;
            }
            m_hasPendingState = false;
        }
    }
    if (!hasState) {
        return;
    }
    m_engineState = state;
    if (IsTerminalState(state)) {
        m_lastElapsedSeconds = RunElapsedSeconds();
        m_running = false;
        m_paused = false;
        if (m_engine) {
            m_engine->Wait(); // join the finished workers on the UI thread
        }
        RecomputeEntryStates();
        SnapProgress();
        UpdateEditChrome();
        UpdateMenuState();
        m_resultText = EngineStateText(state);
        if (m_trayAvailable && m_settings.showNotifications && !m_selfTestMode) {
            std::wstring title = L"SuperCopy";
            std::wstring text;
            bool warning = false;
            if (state == EngineState::Completed) {
                if (m_progress.failedFiles > 0) {
                    text = L"Transfer finished with " + std::to_wstring(m_progress.failedFiles) +
                           L" failed file(s).";
                    warning = true;
                } else {
                    text = L"Transfer complete.";
                }
            } else if (state == EngineState::Cancelled) {
                text = L"Transfer cancelled.";
                warning = true;
            } else if (state == EngineState::Failed) {
                text = L"Transfer failed.";
                warning = true;
            }
            if (!text.empty()) {
                (void)m_tray.ShowBalloon(title, text, warning);
            }
        }
    } else if (m_engine) {
        m_paused = m_engine->IsPaused();
    }
    UpdateTrayText();
    Invalidate();
    RefreshTooltip();
}

void MainWindow::EnsureSnapshotPosts() {
    // UI-thread only. This is the single owner of the coalesced retry timer (N2): workers
    // merely set m_snapshotRetryNeeded and PostMessage.
    if (m_hwnd == nullptr || m_tornDown.load(std::memory_order_acquire)) {
        return;
    }
    const bool retryNeeded = m_snapshotRetryNeeded.exchange(false, std::memory_order_acq_rel);
    bool progressPending = false;
    bool statePending = false;
    bool itemsPending = false;
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        progressPending = m_hasPendingProgress;
        statePending = m_hasPendingState;
        itemsPending = !m_pendingItems.empty();
    }

    bool postFailed = false;
    // Retry any category whose previous PostMessage failed (UI-2). The exchange() guard keeps
    // worker-side and UI-side posters from duplicating a message.
    if (progressPending && !m_progressPosted.exchange(true, std::memory_order_acq_rel)) {
        if (PostMessageW(m_hwnd, kMessageProgress, 0, 0) == FALSE) {
            m_progressPosted.store(false, std::memory_order_release);
            postFailed = true;
        }
    }
    if (statePending && !m_statePosted.exchange(true, std::memory_order_acq_rel)) {
        if (PostMessageW(m_hwnd, kMessageState, 0, 0) == FALSE) {
            m_statePosted.store(false, std::memory_order_release);
            postFailed = true;
        }
    }
    if (itemsPending && !m_itemsPosted.exchange(true, std::memory_order_acq_rel)) {
        if (PostMessageW(m_hwnd, kMessageItem, 0, 0) == FALSE) {
            m_itemsPosted.store(false, std::memory_order_release);
            postFailed = true;
        }
    }

    if (progressPending || statePending || itemsPending || retryNeeded || postFailed) {
        SetTimer(m_hwnd, kSnapshotRetryTimerId, 200, nullptr);
    } else {
        KillTimer(m_hwnd, kSnapshotRetryTimerId);
    }
}

void MainWindow::OnSnapshotRetryTimer() {
    m_snapshotRetryNeeded.store(false, std::memory_order_release);
    EnsureSnapshotPosts();
    if (m_hwnd == nullptr) {
        return;
    }
    bool pending = false;
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        pending = m_hasPendingProgress || m_hasPendingState || !m_pendingItems.empty();
    }
    if (!pending) {
        KillTimer(m_hwnd, kSnapshotRetryTimerId);
    }
}

void MainWindow::ComputeLayout() {
    m_layout = Layout{};
    if (m_hwnd == nullptr) {
        return;
    }
    RECT client{};
    GetClientRect(m_hwnd, &client);
    const float scale = (m_dpi == 0 ? 96.0f : static_cast<float>(m_dpi)) / 96.0f;
    const float width = std::max(1.0f, static_cast<float>(client.right - client.left) / scale);
    const float height = std::max(1.0f, static_cast<float>(client.bottom - client.top) / scale);

    // Contract 4.5: compact below the 880x620 design minimum, tight below 640x400.
    const bool compact = width < 880.0f || height < 620.0f;
    m_layout.client = Rect(0.0f, 0.0f, width, height);
    m_layout.compact = compact;
    m_layout.tight = width < 640.0f || height < 400.0f;
    m_layout.rowHeight = theme::kRowHeight;

    const float margin = compact ? theme::kSpace3 : theme::kSpace5; // 12 / 24
    const float commandTop = compact ? theme::kSpace2 : theme::kSpace4; // 8 / 16
    const float commandHeight = compact ? 40.0f : theme::kCommandRowHeight; // 40 / 44
    const float contentWidth = std::max(1.0f, width - 2.0f * margin);
    m_layout.commandRow =
        Rect(margin, commandTop, margin + contentWidth, commandTop + commandHeight);

    const float buttonTop = commandTop + (commandHeight - theme::kButtonHeight) * 0.5f;
    if (compact) {
        m_layout.addFiles = Rect(margin, buttonTop, margin + 112.0f, buttonTop + 32.0f);
        m_layout.addFolder = Rect(margin + 120.0f, buttonTop, margin + 232.0f, buttonTop + 32.0f);
        m_layout.removeButton = Rect(margin + 240.0f, buttonTop, margin + 320.0f, buttonTop + 32.0f);
        m_layout.clearButton = Rect(margin + 328.0f, buttonTop, margin + 392.0f, buttonTop + 32.0f);
    } else {
        m_layout.addFiles = Rect(margin, buttonTop, margin + 128.0f, buttonTop + 32.0f);
        m_layout.addFolder = Rect(margin + 136.0f, buttonTop, margin + 264.0f, buttonTop + 32.0f);
        m_layout.removeButton = Rect(margin + 272.0f, buttonTop, margin + 368.0f, buttonTop + 32.0f);
        m_layout.clearButton = Rect(margin + 376.0f, buttonTop, margin + 456.0f, buttonTop + 32.0f);
    }

    // Source row (label column 96 + 12 gap).
    const float sourceTop = commandTop + commandHeight + theme::kSpace2;
    const float sourceHeight = compact ? 44.0f : 56.0f;
    m_layout.sourceRow = Rect(margin, sourceTop, margin + contentWidth, sourceTop + sourceHeight);
    m_layout.sourceLabel = Rect(margin, sourceTop, margin + 96.0f, sourceTop + sourceHeight);
    m_layout.sourceField =
        Rect(margin + 108.0f, sourceTop, margin + contentWidth, sourceTop + sourceHeight);

    // Destination row: label, native EDIT frame, Browse.
    const float destinationTop = sourceTop + sourceHeight + theme::kSpace1;
    const float destinationHeight = compact ? 36.0f : 40.0f;
    m_layout.destinationRow =
        Rect(margin, destinationTop, margin + contentWidth, destinationTop + destinationHeight);
    m_layout.destinationLabel =
        Rect(margin, destinationTop, margin + 96.0f, destinationTop + destinationHeight);
    m_layout.browseButton = Rect(margin + contentWidth - 96.0f, destinationTop,
                                 margin + contentWidth, destinationTop + destinationHeight);
    m_layout.destinationField =
        Rect(margin + 108.0f, destinationTop, m_layout.browseButton.left - theme::kSpace2,
             destinationTop + destinationHeight);

    // Body split: left file list, right options rail (contract 4.2).
    const float bodyTop = destinationTop + destinationHeight + theme::kSpace2;
    const float statusHeight = compact ? 88.0f : theme::kStatusStripHeight;
    const float bottomMargin = compact ? theme::kSpace2 : theme::kSpace4;
    const float stripTop = height - statusHeight - bottomMargin;
    const float railWidth = compact ? 236.0f : (width < 1040.0f ? 288.0f : 320.0f);
    const float railX = margin + contentWidth - railWidth;
    const float railGap = compact ? theme::kSpace3 : theme::kSpace5;
    const float leftWidth = std::max(1.0f, contentWidth - railWidth - railGap);
    const float bodyHeight = std::max(1.0f, stripTop - theme::kSpace2 - bodyTop);

    m_layout.listFrame = Rect(margin, bodyTop, margin + leftWidth, bodyTop + bodyHeight);
    const float headerHeight = compact ? 32.0f : theme::kListHeaderHeight;
    m_layout.listHeaderHeight = headerHeight;
    m_layout.listHeader = Rect(margin, bodyTop, margin + leftWidth, bodyTop + headerHeight);
    m_layout.listBody =
        Rect(margin, bodyTop + headerHeight, margin + leftWidth, bodyTop + bodyHeight);

    m_layout.optionsRail = Rect(railX, bodyTop, railX + railWidth, bodyTop + bodyHeight);
    m_layout.railWidth = railWidth;

    // Column rects: exact 4.2 geometry at regular sizes, the 4.5 tight column set at compact.
    const float headerTop = bodyTop;
    const float columnRight = margin + leftWidth - theme::kContentInset;
    float sizeWidth = 0.0f;
    float stateWidth = 0.0f;
    float progressWidth = 0.0f;
    float columnGap = 0.0f;
    if (compact) {
        sizeWidth = 64.0f;
        stateWidth = 72.0f;
        progressWidth = 72.0f;
        columnGap = 4.0f;
    } else if (leftWidth >= 640.0f) {
        sizeWidth = theme::kColumnWidthSizeWide;
        stateWidth = theme::kColumnWidthStateWide;
        progressWidth = theme::kColumnWidthProgressWide;
        columnGap = theme::kColumnGapWide;
    } else {
        sizeWidth = theme::kColumnWidthSizeCompact;
        stateWidth = theme::kColumnWidthStateCompact;
        progressWidth = theme::kColumnWidthProgressCompact;
        columnGap = theme::kColumnGapCompact;
    }
    float cursor = columnRight;
    m_layout.listHeaderProgress = Rect(cursor - progressWidth, headerTop, cursor,
                                       headerTop + headerHeight);
    cursor -= progressWidth + columnGap;
    m_layout.listHeaderState = Rect(cursor - stateWidth, headerTop, cursor,
                                    headerTop + headerHeight);
    cursor -= stateWidth + columnGap;
    m_layout.listHeaderSize = Rect(cursor - sizeWidth, headerTop, cursor, headerTop + headerHeight);
    cursor -= sizeWidth + columnGap;
    m_layout.listHeaderName =
        Rect(margin + theme::kContentInset, headerTop, cursor, headerTop + headerHeight);

    // Options rail cards (contract 3.9 / 4.2): Transfer 128, Copy options 104, Performance 68.
    const float cardX = railX;
    const float cardWidth = railWidth;
    m_layout.railTransfer = Rect(cardX, bodyTop, cardX + cardWidth, bodyTop + 128.0f);
    m_layout.railMode = Rect(cardX + theme::kCardPadding, bodyTop + 28.0f,
                             cardX + theme::kCardPadding + 200.0f, bodyTop + 60.0f);
    m_layout.railPolicy = Rect(cardX + theme::kCardPadding, bodyTop + 88.0f,
                               cardX + cardWidth - theme::kCardPadding, bodyTop + 120.0f);
    m_layout.railOptions = Rect(cardX, bodyTop + 136.0f, cardX + cardWidth, bodyTop + 240.0f);
    const float columnWidth = (cardWidth - 16.0f - 8.0f) * 0.5f;
    m_layout.railVerify = Rect(cardX + 8.0f, bodyTop + 164.0f, cardX + 8.0f + columnWidth,
                               bodyTop + 196.0f);
    m_layout.railTimestamps =
        Rect(cardX + 16.0f + columnWidth, bodyTop + 164.0f, cardX + 16.0f + 2.0f * columnWidth,
             bodyTop + 196.0f);
    m_layout.railAttributes = Rect(cardX + 8.0f, bodyTop + 200.0f, cardX + 8.0f + columnWidth,
                                   bodyTop + 232.0f);
    m_layout.railAcl =
        Rect(cardX + 16.0f + columnWidth, bodyTop + 200.0f, cardX + 16.0f + 2.0f * columnWidth,
             bodyTop + 232.0f);
    m_layout.railPerformance = Rect(cardX, bodyTop + 248.0f, cardX + cardWidth, bodyTop + 316.0f);
    m_layout.railWorkers =
        Rect(cardX + theme::kCardPadding, bodyTop + 276.0f, cardX + theme::kCardPadding + 128.0f,
             bodyTop + 308.0f);
    m_layout.railWorkersMinus =
        Rect(m_layout.railWorkers.left, m_layout.railWorkers.top,
             m_layout.railWorkers.left + theme::kStepperButtonWidth, bodyTop + 308.0f);
    m_layout.railWorkersValue =
        Rect(m_layout.railWorkersMinus.right, m_layout.railWorkers.top,
             m_layout.railWorkersMinus.right + theme::kStepperValueWidth, bodyTop + 308.0f);
    m_layout.railWorkersPlus =
        Rect(m_layout.railWorkersValue.right, m_layout.railWorkers.top,
             m_layout.railWorkersValue.right + theme::kStepperButtonWidth, bodyTop + 308.0f);

    // Action/status strip (contract 3.10 / 4.2 / 4.5): pinned at the bottom at every size.
    m_layout.actionStrip = Rect(0.0f, stripTop, width, stripTop + statusHeight);
    m_layout.statusHeight = statusHeight;
    m_layout.actionClusterWidth = 300.0f;
    if (compact) {
        m_layout.progressTrack =
            Rect(margin, stripTop + 14.0f, width - 312.0f, stripTop + 20.0f);
        m_layout.progressPercent =
            Rect(width - 300.0f, stripTop + 8.0f, width - 256.0f, stripTop + 24.0f);
        m_layout.stateText = Rect(margin, stripTop + 24.0f, width - 256.0f, stripTop + 44.0f);
        m_layout.detailText = Rect(margin, stripTop + 46.0f, width - 256.0f, stripTop + 62.0f);
        m_layout.actionCopy =
            Rect(width - 220.0f, stripTop + 28.0f, width - 116.0f, stripTop + 60.0f);
        m_layout.actionMove =
            Rect(width - 108.0f, stripTop + 28.0f, width - 12.0f, stripTop + 60.0f);
        m_layout.actionPause =
            Rect(width - 196.0f, stripTop + 28.0f, width - 100.0f, stripTop + 60.0f);
        m_layout.actionCancel =
            Rect(width - 92.0f, stripTop + 28.0f, width - 12.0f, stripTop + 60.0f);
    } else {
        m_layout.progressTrack =
            Rect(margin, stripTop + 20.0f, width - 404.0f, stripTop + 28.0f);
        m_layout.progressPercent =
            Rect(width - 392.0f, stripTop + 14.0f, width - 348.0f, stripTop + 30.0f);
        m_layout.stateText = Rect(margin, stripTop + 36.0f, width - 348.0f, stripTop + 60.0f);
        m_layout.detailText = Rect(margin, stripTop + 62.0f, width - 348.0f, stripTop + 80.0f);
        m_layout.actionCopy =
            Rect(width - 276.0f, stripTop + 34.0f, width - 144.0f, stripTop + 70.0f);
        m_layout.actionMove =
            Rect(width - 136.0f, stripTop + 34.0f, width - 24.0f, stripTop + 70.0f);
        m_layout.actionPause =
            Rect(width - 240.0f, stripTop + 34.0f, width - 128.0f, stripTop + 70.0f);
        m_layout.actionCancel =
            Rect(width - 120.0f, stripTop + 34.0f, width - 24.0f, stripTop + 70.0f);
    }
    m_layout.actionResume = m_layout.actionPause;

    // Empty state (contract 3.8 / 4.2): centered in the list body, max 360 DIP wide.
    const float listBodyTop = bodyTop + headerHeight;
    const float listBodyHeight = bodyHeight - headerHeight;
    const float centerX = margin + leftWidth * 0.5f;
    const float halfWidth = theme::kEmptyStateMaxWidth * 0.5f;
    const float titleY =
        listBodyTop + std::max(theme::kSpace5,
                               (listBodyHeight - theme::kEmptyStateMinHeightForBody) * 0.5f);
    m_layout.emptyState = m_layout.listBody;
    m_layout.emptyTitle = Rect(centerX - halfWidth, titleY, centerX + halfWidth,
                               titleY + theme::kEmptyStateTitleHeight);
    m_layout.emptyBody =
        Rect(centerX - halfWidth, titleY + theme::kSpace6, centerX + halfWidth,
             titleY + theme::kSpace6 + theme::kEmptyStateBodyHeight);
    const float emptyButtonTop = m_layout.emptyBody.bottom + theme::kSpace2;
    m_layout.emptyAddFiles = Rect(centerX - 136.0f, emptyButtonTop, centerX - 8.0f,
                                  emptyButtonTop + theme::kButtonHeight);
    m_layout.emptyAddFolder = Rect(centerX + 8.0f, emptyButtonTop, centerX + 136.0f,
                                   emptyButtonTop + theme::kButtonHeight);

    // Virtualization and scroll clamps.
    const int visible = static_cast<int>(std::floor(theme::Height(m_layout.listBody) /
                                                    theme::kRowHeight));
    m_layout.visibleRows = std::max(1, visible);
    const int rowCount = static_cast<int>(m_entries.size());
    m_scrollOffset =
        std::clamp(m_scrollOffset, 0, std::max(0, rowCount - m_layout.visibleRows));
    if (m_focusedRow >= rowCount) {
        m_focusedRow = rowCount > 0 ? rowCount - 1 : -1;
    }

    const float railContentBottom = std::max({ m_layout.railTransfer.bottom,
                                               m_layout.railOptions.bottom,
                                               m_layout.railPerformance.bottom });
    const float railContentHeight = railContentBottom - bodyTop;
    const float railViewport = theme::Height(m_layout.optionsRail);
    m_railScrollOffset =
        std::clamp(m_railScrollOffset, 0.0f, std::max(0.0f, railContentHeight - railViewport));

    // Keep the keyboard focus on a control that exists in this state.
    UiHit focusOrder[24]{};
    const int focusCount = BuildFocusOrder(focusOrder, 24);
    if (focusCount > 0 && FocusIndex(focusOrder, focusCount, m_focused) < 0) {
        m_focused = focusOrder[0];
    }
}

HitResult MainWindow::HitTest(POINT pixel) const {
    HitResult result;
    const D2D1_POINT_2F dip = m_renderer.PixelToDip(pixel);
    const auto contains = [&dip](const D2D1_RECT_F& rect) {
        return Contains(rect, dip.x, dip.y);
    };

    // Command row: disabled buttons are not hit targets (contract 3.3).
    if (!m_running) {
        if (contains(m_layout.addFiles)) {
            result.hit = UiHit::AddFiles;
            return result;
        }
        if (contains(m_layout.addFolder)) {
            result.hit = UiHit::AddFolder;
            return result;
        }
        if (AnySelected() && contains(m_layout.removeButton)) {
            result.hit = UiHit::Remove;
            return result;
        }
        if (!m_entries.empty() && contains(m_layout.clearButton)) {
            result.hit = UiHit::Clear;
            return result;
        }
    }

    if (contains(m_layout.sourceField)) {
        result.hit = UiHit::SourceField;
        return result;
    }

    if (!m_running) {
        if (contains(m_layout.destinationField)) {
            result.hit = UiHit::DestinationField;
            return result;
        }
        if (contains(m_layout.browseButton)) {
            result.hit = UiHit::Browse;
            return result;
        }

        // Options rail: hit rects are content coordinates, so add the compact scroll offset.
        if (!RectIsEmpty(m_layout.optionsRail) && contains(m_layout.optionsRail)) {
            const float railY = dip.y + m_railScrollOffset;
            const int mode = RailSegmentIndex(m_layout.railMode, 2, dip.x, railY);
            if (mode == 0) {
                result.hit = UiHit::RailModeCopy;
                return result;
            }
            if (mode == 1) {
                result.hit = UiHit::RailModeMove;
                return result;
            }
            const int policy = RailSegmentIndex(m_layout.railPolicy, 3, dip.x, railY);
            if (policy == 0) {
                result.hit = UiHit::RailPolicyOverwrite;
                return result;
            }
            if (policy == 1) {
                result.hit = UiHit::RailPolicySkip;
                return result;
            }
            if (policy == 2) {
                result.hit = UiHit::RailPolicyRename;
                return result;
            }
            if (Contains(m_layout.railVerify, dip.x, railY)) {
                result.hit = UiHit::RailVerify;
                return result;
            }
            if (Contains(m_layout.railTimestamps, dip.x, railY)) {
                result.hit = UiHit::RailTimestamps;
                return result;
            }
            if (Contains(m_layout.railAttributes, dip.x, railY)) {
                result.hit = UiHit::RailAttributes;
                return result;
            }
            if (Contains(m_layout.railAcl, dip.x, railY)) {
                result.hit = UiHit::RailAcl;
                return result;
            }
            if (Contains(m_layout.railWorkersMinus, dip.x, railY)) {
                result.hit = UiHit::RailWorkersMinus;
                return result;
            }
            if (Contains(m_layout.railWorkersPlus, dip.x, railY)) {
                result.hit = UiHit::RailWorkersPlus;
                return result;
            }
        }

        // Empty-state buttons live inside the list body and exist only while the list is empty.
        if (m_entries.empty() && Contains(m_layout.emptyAddFiles, dip.x, dip.y)) {
            result.hit = UiHit::EmptyAddFiles;
            return result;
        }
        if (m_entries.empty() && Contains(m_layout.emptyAddFolder, dip.x, dip.y)) {
            result.hit = UiHit::EmptyAddFolder;
            return result;
        }
    }

    // Status strip: only the actions visible in the current state are hit targets (4.3).
    if (m_running) {
        if (m_paused) {
            if (contains(m_layout.actionResume)) {
                result.hit = UiHit::Resume;
                return result;
            }
        } else if (contains(m_layout.actionPause)) {
            result.hit = UiHit::Pause;
            return result;
        }
        if (contains(m_layout.actionCancel)) {
            result.hit = UiHit::Cancel;
            return result;
        }
    } else {
        const bool canStart = !m_entries.empty() && !TrimCopy(m_destination).empty() &&
                              !m_destinationInvalid && m_destinationError.empty();
        if (canStart && contains(m_layout.actionCopy)) {
            result.hit = UiHit::Copy;
            return result;
        }
        if (canStart && contains(m_layout.actionMove)) {
            result.hit = UiHit::Move;
            return result;
        }
    }

    // File list rows (single tab stop; header is not clickable).
    if (!RectIsEmpty(m_layout.listBody) && Contains(m_layout.listBody, dip.x, dip.y)) {
        const int row = ListRowFromY(m_layout, dip.y, m_scrollOffset);
        if (row >= 0 && row < static_cast<int>(m_entries.size())) {
            result.hit = UiHit::List;
            result.row = row;
        }
    }
    return result;
}

void MainWindow::UpdateEditPosition() {
    if (m_edit == nullptr || m_hwnd == nullptr) {
        return;
    }
    if (RectIsEmpty(m_layout.destinationField)) {
        ShowWindow(m_edit, SW_HIDE);
        return;
    }
    ShowWindow(m_edit, SW_SHOW);
    // The D2D frame is painted around the EDIT: inset the native control by the 2-DIP focus
    // stroke so the OS border never shows (contract 3.4).
    const D2D1_RECT_F box = Inset(m_layout.destinationField, theme::kStrokeFocus);
    const int left = theme::Px(box.left, m_dpi);
    const int top = theme::Px(box.top, m_dpi);
    const int width = std::max(10, theme::Px(theme::Width(box), m_dpi));
    const int height = std::max(10, theme::Px(theme::Height(box), m_dpi));
    SetWindowPos(m_edit, nullptr, left, top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
}

void MainWindow::UpdateEditFont() {
    if (m_edit == nullptr) {
        return;
    }
    HFONT font = CreateFontW(-MulDiv(14, static_cast<int>(m_dpi), 96), 0, 0, 0, FW_NORMAL,
                             FALSE, FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                             CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH,
                             UiFontFamily());
    if (font == nullptr) {
        return;
    }
    if (m_editFont != nullptr) {
        DeleteObject(m_editFont);
    }
    m_editFont = font;
    SendMessageW(m_edit, WM_SETFONT, reinterpret_cast<WPARAM>(m_editFont), TRUE);
}

void MainWindow::UpdateEditChrome() {
    if (m_edit == nullptr) {
        return;
    }
    EnableWindow(m_edit, m_running ? FALSE : TRUE);
    UpdateEditPosition();
}

void MainWindow::RebuildEditBrush() {
    if (m_editBrush != nullptr) {
        DeleteObject(m_editBrush);
        m_editBrush = nullptr;
    }
    const COLORREF background =
        m_highContrast ? GetSysColor(COLOR_WINDOW) : RgbFromColor(theme::kSurface);
    m_editBrush = CreateSolidBrush(background);
}

void MainWindow::RefreshAccessibilitySettings() {
    const bool highContrast = QueryHighContrastEnabled();
    const bool reducedMotion = QueryReducedMotion();
    const bool highContrastChanged = highContrast != m_highContrast;
    m_highContrast = highContrast;
    m_reducedMotion = reducedMotion;

    if (highContrastChanged) {
        // Brushes are cached per render target; drop them once so the next frame rebuilds
        // against the system high-contrast colors (contract 5.4). Renderer.* is not modified.
        m_renderer.ReleaseDeviceResources();
        RebuildEditBrush();
        Invalidate();
    }
    if (m_reducedMotion) {
        StopMotion();
        SnapProgress();
        Invalidate();
    }
}

void MainWindow::RecomputeLayoutForCurrentDpi() {
    m_renderer.OnDpiChanged(m_dpi, m_hwnd);
    UpdateEditFont();
    RebuildEditBrush();
    ComputeLayout();
    UpdateEditPosition();
    Invalidate();
}

void MainWindow::ReadEditDestination() {
    if (m_edit == nullptr) {
        return;
    }
    std::wstring updated;
    const int length = GetWindowTextLengthW(m_edit);
    if (length > 0) {
        std::vector<wchar_t> buffer(static_cast<size_t>(length) + 1, L'\0');
        GetWindowTextW(m_edit, buffer.data(), length + 1);
        updated.assign(buffer.data());
    }
    // Only a real edit clears the validation state; OnPaint also calls this every frame.
    if (updated != m_destination) {
        m_destination = std::move(updated);
        m_destinationInvalid = false;
        m_destinationError.clear();
    }
}

void MainWindow::AdjustEntryCounter(EntryCounters& counters, ItemState state, int delta) {
    const auto adjust = [delta](size_t& value) {
        if (delta >= 0) {
            value += static_cast<size_t>(delta);
        } else {
            const size_t amount = static_cast<size_t>(-delta);
            value = value >= amount ? value - amount : 0;
        }
    };
    switch (state) {
    case ItemState::Pending:
    case ItemState::Queued: adjust(counters.queued); break;
    case ItemState::Copying: adjust(counters.copying); break;
    case ItemState::Paused: adjust(counters.paused); break;
    case ItemState::Done: adjust(counters.done); break;
    case ItemState::Failed: adjust(counters.failed); break;
    case ItemState::Skipped: adjust(counters.skipped); break;
    case ItemState::Cancelled: adjust(counters.cancelled); break;
    }
}

ItemState MainWindow::AggregateEntry(const EntryCounters& counters) {
    if (counters.Total() == 0) {
        return ItemState::Pending;
    }
    if (counters.copying > 0) {
        return ItemState::Copying;
    }
    if (counters.paused > 0) {
        return ItemState::Paused;
    }
    if (counters.failed > 0) {
        return ItemState::Failed;
    }
    if (counters.cancelled > 0) {
        return ItemState::Cancelled;
    }
    const size_t terminal = counters.done + counters.skipped;
    if (terminal == counters.Total()) {
        return counters.skipped > 0 ? ItemState::Skipped : ItemState::Done;
    }
    return ItemState::Queued;
}

void MainWindow::BuildEntryIndex() {
    m_itemIdToEntry.clear();
    m_entryCounters.assign(m_entries.size(), EntryCounters{});
    m_entryStates.assign(m_entries.size(), ItemState::Pending);

    for (size_t entryIndex = 0;
         entryIndex < m_entryItemIds.size() && entryIndex < m_entryCounters.size(); ++entryIndex) {
        for (uint64_t id : m_entryItemIds[entryIndex]) {
            m_itemIdToEntry[id] = entryIndex;
            const auto found = m_itemStates.find(id);
            AdjustEntryCounter(m_entryCounters[entryIndex],
                               found != m_itemStates.end() ? found->second : ItemState::Pending,
                               1);
        }
    }
    for (size_t entryIndex = 0; entryIndex < m_entryCounters.size(); ++entryIndex) {
        m_entryStates[entryIndex] = AggregateEntry(m_entryCounters[entryIndex]);
    }
}

void MainWindow::ApplyItemStateToEntry(uint64_t id, ItemState previousState,
                                       ItemState newState) {
    const auto found = m_itemIdToEntry.find(id);
    if (found == m_itemIdToEntry.end() || found->second >= m_entryCounters.size()) {
        return;
    }
    EntryCounters& counters = m_entryCounters[found->second];
    AdjustEntryCounter(counters, previousState, -1);
    AdjustEntryCounter(counters, newState, 1);
    m_entryStates[found->second] = AggregateEntry(counters);
}

void MainWindow::RecomputeEntryStates() {
    BuildEntryIndex();
}

void MainWindow::Invalidate() {
    if (m_hwnd != nullptr) {
        InvalidateRect(m_hwnd, nullptr, FALSE);
    }
}

void MainWindow::AddFilesDialog() {
    std::vector<std::wstring> paths;
    if (ShowOpenDialog(m_hwnd, false, true, paths)) {
        AddPaths(paths);
    }
}

void MainWindow::AddFolderDialog() {
    std::vector<std::wstring> paths;
    if (ShowOpenDialog(m_hwnd, true, true, paths)) {
        AddPaths(paths);
    }
}

void MainWindow::AddPaths(const std::vector<std::wstring>& paths) {
    if (m_running) {
        return;
    }
    if (m_entryKeys.size() != m_entries.size()) {
        m_entryKeys.clear();
        for (const SourceEntry& entry : m_entries) {
            m_entryKeys.insert(PathKey(entry.path));
        }
    }

    bool added = false;
    for (const std::wstring& rawPath : paths) {
        std::wstring path = TrimCopy(rawPath);
        if (path.empty()) {
            continue;
        }
        // CLI/Explorer may hand us relative paths; the engine requires absolute ones for its
        // extended-length prefix (PH2B-6).
        path = PathUtils::NormalizePath(path);
        if (path.empty()) {
            continue;
        }
        const std::wstring key = PathKey(path);
        // Hash-set duplicate check keeps a large drop O(n) instead of O(n^2) (UI-12).
        if (!m_entryKeys.insert(key).second) {
            continue;
        }
        SourceEntry entry;
        entry.path = path;
        if (PathUtils::DirectoryExists(path)) {
            entry.isDirectory = true;
            entry.size = 0;
        } else if (PathUtils::FileExists(path)) {
            entry.isDirectory = false;
            entry.size = PathUtils::GetFileSize(path);
        } else {
            m_entryKeys.erase(key);
            continue;
        }
        m_entries.push_back(entry);
        m_entryItemIds.emplace_back();
        added = true;
    }

    if (added) {
        RecomputeEntryStates();
        ComputeLayout();
        UpdateMenuState();
        Invalidate();
    }
}

void MainWindow::RemoveSelected() {
    if (m_running) {
        return;
    }
    std::vector<SourceEntry> keptEntries;
    std::vector<std::vector<uint64_t>> keptIds;
    keptEntries.reserve(m_entries.size());
    keptIds.reserve(m_entries.size());
    for (size_t index = 0; index < m_entries.size(); ++index) {
        if (m_entries[index].selected) {
            continue;
        }
        keptEntries.push_back(m_entries[index]);
        keptIds.push_back(index < m_entryItemIds.size() ? m_entryItemIds[index]
                                                        : std::vector<uint64_t>{});
    }
    m_entries.swap(keptEntries);
    m_entryItemIds.swap(keptIds);
    m_selectionAnchor = -1;
    m_entryKeys.clear();
    for (const SourceEntry& entry : m_entries) {
        m_entryKeys.insert(PathKey(entry.path));
    }
    RecomputeEntryStates();
    ComputeLayout();
    UpdateMenuState();
    Invalidate();
}

void MainWindow::ClearEntries() {
    if (m_running) {
        return;
    }
    m_entries.clear();
    m_entryKeys.clear();
    m_entryItemIds.clear();
    m_entryStates.clear();
    m_entryCounters.clear();
    m_itemIdToEntry.clear();
    m_itemStates.clear();
    m_selectionAnchor = -1;
    m_scrollOffset = 0;
    m_progress = CopyProgress{};
    m_hasProgress = false;
    m_resultText.clear();
    m_engineState = EngineState::Idle;
    m_destinationError.clear();
    SnapProgress();
    RecomputeEntryStates();
    ComputeLayout();
    UpdateMenuState();
    Invalidate();
}

bool MainWindow::BrowseDestination() {
    if (m_running) {
        return false;
    }
    std::vector<std::wstring> paths;
    if (ShowOpenDialog(m_hwnd, true, false, paths) && !paths.empty()) {
        SetWindowTextW(m_edit, paths.front().c_str());
        // EN_CHANGE updates m_destination; force it in case the text was identical.
        m_destination = paths.front();
        m_destinationInvalid = false;
        m_destinationError.clear();
        Invalidate();
        return true;
    }
    return false;
}

ConflictPolicy MainWindow::CurrentPolicy() const {
    switch (m_policyIndex) {
    case 1: return ConflictPolicy::Skip;
    case 2: return ConflictPolicy::Rename;
    default: return ConflictPolicy::Overwrite;
    }
}

void MainWindow::StartOperation(JobKind kind) {
    if (m_running) {
        return;
    }
    ReadEditDestination();
    // A previously validated invalid destination must not start from a stale keyboard path.
    if (m_destinationInvalid || !m_destinationError.empty()) {
        UpdateMenuState();
        Invalidate();
        return;
    }
    const std::wstring destination = TrimCopy(m_destination);
    if (m_entries.empty()) {
        ShowInfo(L"Add at least one file or folder first.");
        return;
    }
    if (destination.empty()) {
        m_destinationInvalid = true;
        m_destinationError = L"Choose a destination folder.";
        UpdateMenuState();
        Invalidate();
        ShowInfo(L"Choose a destination folder first.");
        return;
    }
    const std::wstring normalizedDestination = PathUtils::NormalizePath(destination);
    if (PathUtils::FileExists(normalizedDestination)) {
        m_destinationInvalid = true;
        m_destinationError = L"The destination is a file, not a folder.";
        UpdateMenuState();
        Invalidate();
        ShowInfo(L"The destination path is an existing file, not a folder.");
        return;
    }
    if (!PathUtils::EnsureDirectoryExists(normalizedDestination)) {
        m_destinationInvalid = true;
        m_destinationError = L"The destination folder could not be created.";
        UpdateMenuState();
        Invalidate();
        ShowInfo(L"The destination folder could not be created.");
        return;
    }
    m_destinationInvalid = false;
    m_destinationError.clear();

    std::vector<JobItem> items;
    std::vector<std::vector<uint64_t>> entryIds;
    entryIds.reserve(m_entries.size());
    uint64_t nextId = 0;

    for (const SourceEntry& entry : m_entries) {
        std::vector<JobItem> scanned;
        if (entry.isDirectory) {
            const std::wstring name = PathUtils::GetFileName(entry.path);
            const std::wstring destinationRoot =
                name.empty() ? normalizedDestination
                             : PathUtils::CombinePath(normalizedDestination, name);
            if (PathUtils::IsSamePath(entry.path, destinationRoot) ||
                PathUtils::IsDestinationInsideSource(entry.path, destinationRoot)) {
                ShowInfo(L"The destination cannot be inside the selected source folder.");
                return;
            }
            PathUtils::ScanDirectory(entry.path, destinationRoot, kind, scanned, nextId);
        } else if (PathUtils::FileExists(entry.path)) {
            JobItem item;
            item.id = ++nextId;
            item.source = entry.path;
            item.destination =
                PathUtils::CombinePath(normalizedDestination, PathUtils::GetFileName(entry.path));
            item.size = PathUtils::GetFileSize(entry.path);
            item.kind = kind;
            item.isDirectory = false;
            item.state = ItemState::Queued;
            scanned.push_back(item);
        }

        std::vector<uint64_t> ids;
        ids.reserve(scanned.size());
        for (JobItem& item : scanned) {
            ids.push_back(item.id);
            items.push_back(std::move(item));
        }
        entryIds.push_back(std::move(ids));
    }

    if (items.empty()) {
        ShowInfo(L"Nothing to copy: the selected items no longer exist.");
        return;
    }

    // Join any leftover workers from the previous run and start a new snapshot generation so
    // stale progress/item messages cannot leak into this run (UI-3).
    if (m_engine) {
        m_engine->Wait();
    }
    m_runGeneration.fetch_add(1, std::memory_order_acq_rel);
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        m_hasPendingProgress = false;
        m_hasPendingState = false;
        m_pendingItems.clear();
    }
    m_progressPosted.store(false, std::memory_order_release);
    m_statePosted.store(false, std::memory_order_release);
    m_itemsPosted.store(false, std::memory_order_release);

    m_entryItemIds.swap(entryIds);
    m_itemStates.clear();
    m_progress = CopyProgress{};
    m_hasProgress = false;
    m_resultText.clear();
    m_paused = false;
    m_engineState = EngineState::Queued;
    m_currentKind = kind;
    m_modeIndex = kind == JobKind::Move ? 1 : 0;
    m_runStartTick = GetTickCount64();
    m_lastElapsedSeconds = 0;
    m_displayProgress = 0.0f;
    StopMotion();
    BuildEntryIndex();

    CopyOptions options = m_options;
    options.conflict = CurrentPolicy();
    options.workers = m_workerSetting;

    m_running = true;
    if (!m_engine->Start(items, options)) {
        m_running = false;
        m_engineState = EngineState::Idle;
        m_resultText = L"Engine could not start";
        SnapProgress();
        ShowInfo(L"The copy engine could not start.");
    } else {
        // The UI thread owns the single snapshot retry timer while a run is active (N2).
        SetTimer(m_hwnd, kSnapshotRetryTimerId, 200, nullptr);
        StartMotion(theme::MotionDuration(m_reducedMotion, theme::kMotionNormalMs));
    }
    UpdateTrayText();
    UpdateEditChrome();
    UpdateMenuState();
    ComputeLayout();
    Invalidate();
}

void MainWindow::PauseOperation() {
    if (!m_running || m_engine->IsPaused()) {
        return;
    }
    m_engine->Pause();
    m_paused = true;
    UpdateTrayText();
    Invalidate();
}

void MainWindow::ResumeOperation() {
    if (!m_running || !m_engine->IsPaused()) {
        return;
    }
    m_engine->Resume();
    m_paused = false;
    UpdateTrayText();
    Invalidate();
}

void MainWindow::CancelOperation() {
    if (!m_running) {
        return;
    }
    m_engine->Cancel();
    UpdateTrayText();
    Invalidate();
}

void MainWindow::SelectRow(int row, bool control, bool shift) {
    if (row < 0 || row >= static_cast<int>(m_entries.size())) {
        return;
    }
    if (shift && m_selectionAnchor >= 0 &&
        m_selectionAnchor < static_cast<int>(m_entries.size())) {
        const int first = std::min(m_selectionAnchor, row);
        const int last = std::max(m_selectionAnchor, row);
        for (SourceEntry& entry : m_entries) {
            entry.selected = false;
        }
        for (int index = first; index <= last; ++index) {
            m_entries[static_cast<size_t>(index)].selected = true;
        }
    } else if (control) {
        m_entries[static_cast<size_t>(row)].selected =
            !m_entries[static_cast<size_t>(row)].selected;
        m_selectionAnchor = row;
    } else {
        for (SourceEntry& entry : m_entries) {
            entry.selected = false;
        }
        m_entries[static_cast<size_t>(row)].selected = true;
        m_selectionAnchor = row;
    }
    UpdateMenuState();

    // Keep the selected row visible.
    ComputeLayout();
    if (row < m_scrollOffset) {
        m_scrollOffset = row;
    } else if (row >= m_scrollOffset + m_layout.visibleRows) {
        m_scrollOffset = row - m_layout.visibleRows + 1;
    }
    Invalidate();
}

void MainWindow::ScrollTo(int offset) {
    ComputeLayout();
    const int maxScroll = std::max(0, static_cast<int>(m_entries.size()) - m_layout.visibleRows);
    const int clamped = std::min(std::max(0, offset), maxScroll);
    if (clamped != m_scrollOffset) {
        m_scrollOffset = clamped;
        Invalidate();
    }
}

bool MainWindow::AnySelected() const {
    for (const SourceEntry& entry : m_entries) {
        if (entry.selected) {
            return true;
        }
    }
    return false;
}

float MainWindow::TargetProgress() const {
    if (m_progress.totalBytes > 0) {
        const double fraction = static_cast<double>(m_progress.completedBytes) /
                                static_cast<double>(m_progress.totalBytes);
        return static_cast<float>(std::clamp(fraction, 0.0, 1.0));
    }
    if (m_progress.totalFiles > 0) {
        const double fraction = static_cast<double>(m_progress.completedFiles) /
                                static_cast<double>(m_progress.totalFiles);
        return static_cast<float>(std::clamp(fraction, 0.0, 1.0));
    }
    return 0.0f;
}

void MainWindow::SnapProgress() {
    m_displayProgress = TargetProgress();
    StopMotion();
}

void MainWindow::StartMotion(int durationMs) {
    if (m_reducedMotion || m_hwnd == nullptr || durationMs <= 0) {
        SnapProgress();
        return;
    }
    m_motionActive = true;
    m_motionEndTick = GetTickCount64() + static_cast<ULONGLONG>(durationMs);
    SetTimer(m_hwnd, kMotionTimerId, 16, nullptr);
}

void MainWindow::StopMotion() {
    m_motionActive = false;
    if (m_hwnd != nullptr) {
        KillTimer(m_hwnd, kMotionTimerId);
    }
}

void MainWindow::OnMotionTimer() {
    if (!m_motionActive) {
        StopMotion();
        return;
    }
    const float target = TargetProgress();
    const float delta = target - m_displayProgress;
    if (std::fabs(delta) <= 0.002f || GetTickCount64() >= m_motionEndTick) {
        m_displayProgress = target;
        StopMotion();
        Invalidate();
        return;
    }
    m_displayProgress += delta * 0.35f;
    if (std::fabs(target - m_displayProgress) <= 0.002f) {
        m_displayProgress = target;
        StopMotion();
    }
    Invalidate();
}

std::wstring MainWindow::SourceSummary() const {
    if (m_entries.empty()) {
        return L"No items";
    }
    uint64_t totalBytes = 0;
    for (const SourceEntry& entry : m_entries) {
        totalBytes += entry.size;
    }
    const bool one = m_entries.size() == 1;
    return std::to_wstring(m_entries.size()) + (one ? L" item " : L" items ") + L"\u00B7 " +
           FormatBytesForUi(totalBytes);
}

std::wstring MainWindow::SelectionSummary() const {
    size_t selectedCount = 0;
    uint64_t selectedBytes = 0;
    uint64_t totalBytes = 0;
    for (const SourceEntry& entry : m_entries) {
        totalBytes += entry.size;
        if (entry.selected) {
            ++selectedCount;
            selectedBytes += entry.size;
        }
    }
    if (selectedCount > 0) {
        return std::to_wstring(selectedCount) + L" selected " + L"\u00B7 " +
               FormatBytesForUi(selectedBytes) + L" of " + FormatBytesForUi(totalBytes);
    }
    if (m_entries.empty()) {
        return L"No items";
    }
    const bool one = m_entries.size() == 1;
    return std::to_wstring(m_entries.size()) + (one ? L" item " : L" items ") + L"\u00B7 " +
           FormatBytesForUi(totalBytes);
}

std::wstring MainWindow::StateTextForModel() const {
    if (m_running) {
        if (m_paused) {
            return L"Paused";
        }
        return m_currentKind == JobKind::Move ? L"Moving" : L"Copying";
    }
    switch (m_engineState) {
    case EngineState::Completed:
        if (m_progress.failedFiles > 0) {
            const std::wstring errors = std::to_wstring(m_progress.failedFiles);
            return L"Completed with " + errors +
                   (m_progress.failedFiles == 1 ? L" error" : L" errors");
        }
        return L"Completed";
    case EngineState::Cancelled:
        return L"Cancelled";
    case EngineState::Failed:
        return L"Failed";
    default:
        return L"Ready";
    }
}

std::wstring MainWindow::FilesPair() const {
    if (m_progress.totalFiles == 0) {
        return std::wstring();
    }
    return std::to_wstring(m_progress.completedFiles) + L"/" +
           std::to_wstring(m_progress.totalFiles) + L" files";
}

std::wstring MainWindow::FormatBytesPair(bool compact) const {
    const uint64_t completed = m_progress.completedBytes;
    const uint64_t total = m_progress.totalBytes;
    if (!compact) {
        return FormatBytesForUi(completed) + L" / " + FormatBytesForUi(total);
    }
    double completedValue = 0.0;
    double totalValue = 0.0;
    const wchar_t* completedUnit = L"B";
    const wchar_t* totalUnit = L"B";
    SplitBytes(completed, completedValue, completedUnit);
    SplitBytes(total, totalValue, totalUnit);
    wchar_t buffer[96]{};
    if (wcscmp(completedUnit, totalUnit) == 0) {
        swprintf_s(buffer, L"%.1f/%.1f %s", completedValue, totalValue, totalUnit);
    } else {
        swprintf_s(buffer, L"%.1f %s/%.1f %s", completedValue, completedUnit, totalValue,
                   totalUnit);
    }
    return std::wstring(buffer);
}

uint64_t MainWindow::RunElapsedSeconds() const {
    if (m_running && m_runStartTick != 0) {
        return (GetTickCount64() - m_runStartTick) / 1000;
    }
    return m_lastElapsedSeconds;
}

std::wstring MainWindow::ProgressDetailForModel(float stateWidth) const {
    if (m_running) {
        if (m_progress.totalBytes == 0 && m_progress.totalFiles == 0) {
            // Unknown total: static helper text, no indeterminate spinner (contract 2.7).
            return L"Calculating...";
        }
        const std::wstring files = FilesPair();
        if (m_paused) {
            std::wstring detail = FormatBytesPair(false);
            if (!files.empty()) {
                detail += L" \u00B7 " + files;
            }
            return detail;
        }
        if (stateWidth >= 600.0f) {
            std::wstring detail = FormatBytesPair(false);
            const std::wstring speed = FormatSpeed(m_progress.currentSpeedBps);
            if (!speed.empty()) {
                detail += L" \u00B7 " + speed;
            }
            const std::wstring remaining = FormatRemainingSeconds(m_progress.etaSeconds);
            if (!remaining.empty()) {
                detail += L" \u00B7 " + remaining;
            }
            if (!files.empty()) {
                detail += L" \u00B7 " + files;
            }
            return detail;
        }
        std::wstring detail = FormatBytesPair(true);
        const std::wstring speed = FormatSpeed(m_progress.currentSpeedBps);
        if (!speed.empty()) {
            detail += L" \u00B7 " + speed;
        }
        if (!files.empty()) {
            detail += L" \u00B7 " + files;
        }
        return detail;
    }

    switch (m_engineState) {
    case EngineState::Completed: {
        std::wstring detail = FilesPair();
        const std::wstring bytes = FormatBytesForUi(m_progress.totalBytes);
        if (!bytes.empty()) {
            detail += (detail.empty() ? L"" : L" \u00B7 ") + bytes;
        }
        detail += L" \u00B7 " + FormatDurationSeconds(RunElapsedSeconds());
        return detail;
    }
    case EngineState::Failed: {
        std::wstring detail = FilesPair();
        if (m_progress.failedFiles > 0) {
            detail += (detail.empty() ? L"" : L" \u00B7 ") +
                      std::to_wstring(m_progress.failedFiles) + L" failed";
        }
        return detail;
    }
    case EngineState::Cancelled: {
        std::wstring detail = FilesPair();
        detail += (detail.empty() ? L"" : L" \u00B7 ") + std::wstring(L"cancelled");
        return detail;
    }
    default:
        if (!m_destinationError.empty()) {
            return m_destinationError;
        }
        if (!m_resultText.empty()) {
            return m_resultText;
        }
        return SourceSummary();
    }
}

void MainWindow::BuildUiModel(UiModel& model) const {
    model = UiModel{};
    const bool running = m_running;
    const bool paused = m_paused;
    const bool canStart = !running && !m_entries.empty() && !TrimCopy(m_destination).empty() &&
                          !m_destinationInvalid && m_destinationError.empty();

    // Legacy fields stay populated so older callers keep working.
    model.destination = m_destination;
    model.selectionText = SelectionSummary();
    model.statusText = FilesPair();
    model.speedText = running ? FormatSpeed(m_progress.currentSpeedBps) : std::wstring();
    model.etaText = running ? FormatEta(m_progress.etaSeconds) : std::wstring();
    model.stateText = StateTextForModel();
    model.itemCount = m_entries.size();
    for (const SourceEntry& entry : m_entries) {
        model.totalBytes += entry.size;
    }
    model.progress01 = m_displayProgress;
    model.running = running;
    model.paused = paused;
    model.advancedOpen = false;
    model.advancedEnabled = !running;
    model.rowCount = m_entries.size();
    model.scrollOffset = m_scrollOffset;
    model.canAdd = !running;
    model.canRemove = !running && AnySelected();
    model.canClear = !running && !m_entries.empty();
    model.canBrowse = !running;
    model.canStart = canStart;
    model.canPause = running && !paused;
    model.canResume = running && paused;
    model.canCancel = running;
    model.hasVerify = m_options.verify;
    model.hasTimestamps = m_options.preserveTimestamps;
    model.hasAttributes = m_options.preserveAttributes;
    model.hasAcl = m_options.preserveAcl;
    model.policyIndex = m_policyIndex;
    model.workers = m_workerSetting;

    // Design-contract fields (02 section 9).
    model.sourceSummary = SourceSummary();
    model.sourceHint = L"Drop files/folders or use Add Files";
    model.destinationHint = L"Choose a destination folder";
    model.selectionSummary = SelectionSummary();
    model.progressDetail = ProgressDetailForModel(theme::Width(m_layout.stateText));
    model.emptyTitle = L"No items yet";
    model.emptyBody = L"Add files or folders, then choose a destination.";
    model.theme = ThemeMode::Light; // v1 always ships the light palette (2.8)
    model.reducedMotion = m_reducedMotion;
    model.highContrast = m_highContrast;
    model.hovered = m_hovered;
    model.focused = m_focused;
    model.focusVisible = m_focusVisible;
    model.destinationValid = !m_destinationInvalid;
    model.destinationEnabled = !running;
    model.pressed = m_pressed;
    model.hoveredRow = m_hoveredRow;
    model.focusedRow = m_focusedRow;
    model.modeIndex = m_modeIndex;
    model.failed = !running && m_engineState == EngineState::Failed;
    model.cancelled = !running && m_engineState == EngineState::Cancelled;
}

void MainWindow::ShowInfo(const wchar_t* message) {
    HideTooltip();
    if (m_selfTestMode || m_hwnd == nullptr) {
        // Headless self-test: never block on a modal dialog; the self-test fails instead.
        return;
    }
    // Icon-less message box on purpose: notification icons play the Windows system sound and
    // would violate the no-sound policy (PH2-2).
    MessageBoxW(m_hwnd, message, L"SuperCopy", MB_OK);
}

// Worker-thread helpers. INVARIANT (N2): a worker may only touch atomics/mutex-protected
// snapshot data and call PostMessage. It must never call HWND/timer/UI APIs; the UI thread owns
// the single coalesced retry timer (kSnapshotRetryTimerId).
void MainWindow::PostProgress(const CopyProgress& progress) {
    if (m_tornDown.load(std::memory_order_acquire)) {
        return; // never touch UI state once the window is being torn down (UI-1)
    }
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        m_pendingProgress = progress;
        m_hasPendingProgress = true;
        m_pendingProgressGeneration = generation;
    }
    if (!m_progressPosted.exchange(true, std::memory_order_acq_rel)) {
        const HWND target = m_postTarget.load(std::memory_order_acquire);
        if (target == nullptr || PostMessageW(target, kMessageProgress, 0, 0) == FALSE) {
            m_progressPosted.store(false, std::memory_order_release);
            m_snapshotRetryNeeded.store(true, std::memory_order_release);
        }
    }
}

void MainWindow::PostItemState(uint64_t id, ItemState state) {
    if (m_tornDown.load(std::memory_order_acquire)) {
        return;
    }
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        PendingItemState pending;
        pending.id = id;
        pending.state = state;
        pending.generation = generation;
        m_pendingItems.push_back(pending);
    }
    if (!m_itemsPosted.exchange(true, std::memory_order_acq_rel)) {
        const HWND target = m_postTarget.load(std::memory_order_acquire);
        if (target == nullptr || PostMessageW(target, kMessageItem, 0, 0) == FALSE) {
            m_itemsPosted.store(false, std::memory_order_release);
            m_snapshotRetryNeeded.store(true, std::memory_order_release);
        }
    }
}

void MainWindow::PostEngineState(EngineState state) {
    if (m_tornDown.load(std::memory_order_acquire)) {
        return;
    }
    const uint64_t generation = m_runGeneration.load(std::memory_order_acquire);
    {
        std::lock_guard<std::mutex> lock(m_snapshotMutex);
        m_pendingState = state;
        m_hasPendingState = true;
        m_pendingStateGeneration = generation;
    }
    if (!m_statePosted.exchange(true, std::memory_order_acq_rel)) {
        const HWND target = m_postTarget.load(std::memory_order_acquire);
        if (target == nullptr || PostMessageW(target, kMessageState, 0, 0) == FALSE) {
            m_statePosted.store(false, std::memory_order_release);
            m_snapshotRetryNeeded.store(true, std::memory_order_release);
        }
    }
}

void MainWindow::GetRow(size_t index, RowView& out) const {
    out = RowView{};
    if (index >= m_entries.size()) {
        return;
    }
    const SourceEntry& entry = m_entries[index];
    out.name = PathUtils::GetFileName(entry.path);
    if (out.name.empty()) {
        out.name = entry.path;
    }
    out.isDirectory = entry.isDirectory;
    out.selected = entry.selected;
    // Contract 3.8: directory names carry a trailing backslash and their Size cell is an
    // em dash (the renderer falls back when sizeText is empty).
    if (entry.isDirectory && !out.name.empty() && out.name.back() != L'\\') {
        out.name.push_back(L'\\');
    }
    if (!entry.isDirectory && entry.size > 0) {
        out.sizeText = FormatBytesForUi(entry.size);
    }
    out.fullPath = entry.path;

    ItemState state = ItemState::Pending;
    if (index < m_entryStates.size()) {
        state = m_entryStates[index];
    }
    out.status = ItemStateText(state);

    if (state == ItemState::Copying || state == ItemState::Paused) {
        if (index < m_entryCounters.size()) {
            const EntryCounters& counters = m_entryCounters[index];
            const size_t total = counters.Total();
            const size_t finished = counters.done + counters.skipped;
            out.progress = total > 0 ? static_cast<float>(finished) /
                                           static_cast<float>(total)
                                     : 0.0f;
        } else {
            out.progress = 0.0f;
        }
    }
}

} // namespace ui
} // namespace supercopy
