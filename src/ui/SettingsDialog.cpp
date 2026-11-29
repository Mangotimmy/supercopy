#include "SettingsDialog.h"

#include "Theme.h"
#include "core/ShellIntegration.h"

#include <commctrl.h>
#include <windowsx.h>

#include <algorithm>
#include <cerrno>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cwchar>
#include <string>
#include <vector>

namespace supercopy {
namespace ui {
namespace {

constexpr wchar_t kDialogClass[] = L"SuperCopySettingsDialogClass";
constexpr wchar_t kPageClass[] = L"SuperCopySettingsPageClass";
constexpr UINT_PTR kNavSubclassId = 1;
constexpr int kIdNav = 1200;

// Native control ids stay exactly as before (persisted behaviour / verification hooks).
enum ControlId : int {
    kIdWorkers = 1001,
    kIdBuffer,
    kIdSmallFile,
    kIdPolicy,
    kIdVerify,
    kIdTimestamps,
    kIdAttributes,
    kIdAcl,
    kIdOwner,
    kIdMinimize,
    kIdCloseToTray,
    kIdNotifications,
    kIdLogPath,
    kIdLogVerbosity,
    kIdRetry,
    kIdTimeout,
    kIdFeedUrl,
    kIdCheckUpdates,
    kIdInstallShell,
    kIdRemoveShell,
    kIdRestore
};

// Token metrics (DIPs) from design contract 2.2/2.3/2.4/3.11.
constexpr int kBodySizeDip = 14;
constexpr int kSectionSizeDip = 16;
constexpr int kCaptionSizeDip = 12;
constexpr int kFooterHeightDip = 32;
constexpr int kFooterButtonWidthDip = 96;
constexpr int kRestoreWidthDip = 128;
constexpr int kNavItemHeightDip = 36;
constexpr int kPagePaddingDip = 16;
constexpr int kLabelColumnDip = 180;
constexpr int kLabelGapDip = 12;
constexpr int kRowHeightDip = 40;
constexpr int kControlHeightDip = 32;
constexpr int kSectionHeightDip = 20;
constexpr int kSectionGapDip = 8;
constexpr int kFieldTextGapDip = 12;
constexpr int kScrollLineDip = 40;

enum PageId : int {
    kPageGeneral = 0,
    kPageTransfer,
    kPageBehavior,
    kPageIntegration,
    kPageUpdates,
    kPageAdvanced,
    kPageCount
};

const wchar_t* const kPageTitles[kPageCount] = {
    L"General", L"Transfer", L"Behavior", L"Integration", L"Updates", L"Advanced"
};

enum class FieldKind {
    Section,
    Label,
    Field,
    FullField,
    Check,
    ButtonA,
    ButtonB,
    Caption
};

enum class FontKind { Body, Strong, Section, Caption };

struct PageControl {
    HWND hwnd = nullptr;
    int page = kPageGeneral;
    FieldKind kind = FieldKind::Field;
    int topDip = 0;
    int heightDip = kControlHeightDip;
    int widthDip = 0; // 0 = fill the field column
    FontKind font = FontKind::Body;
};

struct Metrics {
    int widthDip = 760;
    int heightDip = 560;
    int pad = 16;
    int navX = 16;
    int navY = 16;
    int navW = 200;
    int navH = 488;
    int pageX = 232;
    int pageY = 16;
    int pageW = 512;
    int pageH = 488;
    int labelW = 180;
    int footerY = 512;
    int footerH = 32;
    int restoreX = 16;
    int restoreW = 128;
    int saveX = 648;
    int cancelX = 544;
    int buttonW = 96;
    int errorX = 152;
    int errorW = 384;
};

struct DialogContext {
    HINSTANCE instance = nullptr;
    HWND hwnd = nullptr;
    HWND owner = nullptr;
    HWND page = nullptr;
    HWND nav = nullptr;
    HWND tooltip = nullptr;
    HWND errorLabel = nullptr;
    HWND shellStatus = nullptr;
    HWND restoreButton = nullptr;
    HWND saveButton = nullptr;
    HWND cancelButton = nullptr;

    Settings working;
    Settings result;
    bool accepted = false;
    bool done = false;
    bool policyTouched = false;
    UINT dpi = 96;
    Metrics layout{};
    int pageIndex = kPageGeneral;
    int scrollPx = 0;
    int pageContentBottom[kPageCount] = {};
    int navHover = -1;
    bool navTracking = false;
    bool highContrast = false;
    wchar_t tooltipBuffer[1024] = {};

    HFONT bodyFont = nullptr;
    HFONT strongFont = nullptr;
    HFONT sectionFont = nullptr;
    HFONT captionFont = nullptr;

    HBRUSH canvasBrush = nullptr;
    HBRUSH surfaceBrush = nullptr;
    HBRUSH sunkenBrush = nullptr;
    HBRUSH accentSubtleBrush = nullptr;
    HBRUSH accentBrush = nullptr;
    HBRUSH borderBrush = nullptr;

    COLORREF textPrimary = RGB(0x1B, 0x1B, 0x1B);
    COLORREF textSecondary = RGB(0x5C, 0x5C, 0x5C);
    COLORREF textDisabled = RGB(0xA6, 0xA6, 0xA6);
    COLORREF danger = RGB(0xC4, 0x2B, 0x1C);
    COLORREF selectedText = RGB(0x1B, 0x1B, 0x1B);
    COLORREF borderColor = RGB(0xD1, 0xD1, 0xD1);

    std::vector<PageControl> pageControls;

    HWND workers = nullptr;
    HWND buffer = nullptr;
    HWND smallFile = nullptr;
    HWND policy = nullptr;
    HWND verify = nullptr;
    HWND timestamps = nullptr;
    HWND attributes = nullptr;
    HWND acl = nullptr;
    HWND ownerCheck = nullptr;
    HWND minimize = nullptr;
    HWND closeToTray = nullptr;
    HWND notifications = nullptr;
    HWND logPath = nullptr;
    HWND logVerbosity = nullptr;
    HWND retry = nullptr;
    HWND timeout = nullptr;
    HWND feedUrl = nullptr;
    HWND checkUpdates = nullptr;
    HWND installButton = nullptr;
    HWND removeButton = nullptr;
};

// ---------------------------------------------------------------------------------------------
// Scale / color / font helpers
// ---------------------------------------------------------------------------------------------

int Px(const DialogContext& context, int dip) {
    return MulDiv(dip, static_cast<int>(context.dpi), 96);
}

int Dip(const DialogContext& context, int px) {
    return MulDiv(px, 96, static_cast<int>(context.dpi));
}

COLORREF ToColorRef(const theme::Color& color) {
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

const wchar_t* UiFontFamily() {
    static const bool variableAvailable = FontFamilyExists(theme::kFontFamilyVariable);
    return variableAvailable ? theme::kFontFamilyVariable : theme::kFontFamilyFallback;
}

HFONT CreateUiFont(UINT dpi, int sizeDip, int weight) {
    return CreateFontW(-MulDiv(sizeDip, static_cast<int>(dpi), 96), 0, 0, 0, weight, FALSE,
                       FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                       CLEARTYPE_QUALITY, DEFAULT_PITCH | FF_SWISS, UiFontFamily());
}

void DeleteFonts(DialogContext& context) {
    if (context.bodyFont != nullptr) DeleteObject(context.bodyFont);
    if (context.strongFont != nullptr) DeleteObject(context.strongFont);
    if (context.sectionFont != nullptr) DeleteObject(context.sectionFont);
    if (context.captionFont != nullptr) DeleteObject(context.captionFont);
    context.bodyFont = nullptr;
    context.strongFont = nullptr;
    context.sectionFont = nullptr;
    context.captionFont = nullptr;
}

void CreateFonts(DialogContext& context) {
    DeleteFonts(context);
    context.bodyFont = CreateUiFont(context.dpi, kBodySizeDip, FW_NORMAL);
    context.strongFont = CreateUiFont(context.dpi, kBodySizeDip, FW_SEMIBOLD);
    context.sectionFont = CreateUiFont(context.dpi, kSectionSizeDip, FW_SEMIBOLD);
    context.captionFont = CreateUiFont(context.dpi, kCaptionSizeDip, FW_NORMAL);
}

void DeleteBrushes(DialogContext& context) {
    HBRUSH* brushes[] = { &context.canvasBrush, &context.surfaceBrush, &context.sunkenBrush,
                          &context.accentSubtleBrush, &context.accentBrush, &context.borderBrush };
    for (HBRUSH* brush : brushes) {
        if (*brush != nullptr) {
            DeleteObject(*brush);
        }
        *brush = nullptr;
    }
}

void RebuildBrushes(DialogContext& context) {
    DeleteBrushes(context);
    context.highContrast = QueryHighContrastEnabled();
    const bool hc = context.highContrast;
    const COLORREF canvas = hc ? GetSysColor(COLOR_WINDOW) : ToColorRef(theme::kCanvas);
    const COLORREF surface = hc ? GetSysColor(COLOR_WINDOW) : ToColorRef(theme::kSurface);
    const COLORREF sunken = hc ? GetSysColor(COLOR_WINDOW) : ToColorRef(theme::kSurfaceSunken);
    const COLORREF accentSubtle =
        hc ? GetSysColor(COLOR_HIGHLIGHT) : ToColorRef(theme::kAccentSubtle);
    const COLORREF accent = hc ? GetSysColor(COLOR_HIGHLIGHT) : ToColorRef(theme::kAccent);
    const COLORREF border = hc ? GetSysColor(COLOR_WINDOWFRAME) : ToColorRef(theme::kBorderSubtle);
    context.canvasBrush = CreateSolidBrush(canvas);
    context.surfaceBrush = CreateSolidBrush(surface);
    context.sunkenBrush = CreateSolidBrush(sunken);
    context.accentSubtleBrush = CreateSolidBrush(accentSubtle);
    context.accentBrush = CreateSolidBrush(accent);
    context.borderBrush = CreateSolidBrush(border);
    context.textPrimary = hc ? GetSysColor(COLOR_WINDOWTEXT) : ToColorRef(theme::kTextPrimary);
    context.textSecondary =
        hc ? GetSysColor(COLOR_WINDOWTEXT) : ToColorRef(theme::kTextSecondary);
    context.textDisabled = hc ? GetSysColor(COLOR_GRAYTEXT) : ToColorRef(theme::kTextDisabled);
    context.danger = hc ? GetSysColor(COLOR_WINDOWTEXT) : ToColorRef(theme::kDanger);
    context.selectedText =
        hc ? GetSysColor(COLOR_HIGHLIGHTTEXT) : ToColorRef(theme::kTextPrimary);
    context.borderColor = border;
}

// Parent-drawn page/footer chrome (t10/DR-5): a rounded surface card with the token radius.lg
// and a 1-DIP borderSubtle stroke. Native controls stay on top; this only paints the background.
void PaintRoundedCard(HDC dc, const RECT& rect, int radiusPx, int strokePx, HBRUSH fill,
                      COLORREF border) {
    if (dc == nullptr || fill == nullptr || rect.right <= rect.left || rect.bottom <= rect.top) {
        return;
    }
    const int inset = std::max(0, strokePx / 2);
    HPEN pen = CreatePen(PS_SOLID, std::max(1, strokePx), border);
    HGDIOBJ oldPen = SelectObject(dc, pen != nullptr ? pen : GetStockObject(BLACK_PEN));
    HGDIOBJ oldBrush = SelectObject(dc, fill);
    RoundRect(dc, rect.left + inset, rect.top + inset, rect.right - inset, rect.bottom - inset,
              std::max(0, radiusPx) * 2, std::max(0, radiusPx) * 2);
    SelectObject(dc, oldBrush);
    SelectObject(dc, oldPen);
    if (pen != nullptr) {
        DeleteObject(pen);
    }
}

UINT QueryDialogDpi(HWND window) {
    using GetDpiForWindowFn = UINT(WINAPI*)(HWND);
    HMODULE user32 = GetModuleHandleW(L"user32.dll");
    if (user32 != nullptr) {
        const auto getDpi = reinterpret_cast<GetDpiForWindowFn>(
            reinterpret_cast<void*>(GetProcAddress(user32, "GetDpiForWindow")));
        if (getDpi != nullptr) {
            const UINT dpi = getDpi(window);
            if (dpi != 0) {
                return dpi;
            }
        }
    }
    HDC dc = GetDC(window);
    if (dc == nullptr) {
        return 96;
    }
    const UINT dpi = static_cast<UINT>(GetDeviceCaps(dc, LOGPIXELSY));
    ReleaseDC(window, dc);
    return dpi == 0 ? 96 : dpi;
}

void GetWorkAreaPx(HWND owner, RECT& workArea) {
    workArea = RECT{ 0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN) };
    HWND reference = owner != nullptr ? owner : GetDesktopWindow();
    MONITORINFO monitor{};
    monitor.cbSize = sizeof(monitor);
    if (GetMonitorInfoW(MonitorFromWindow(reference, MONITOR_DEFAULTTONEAREST), &monitor)) {
        workArea = monitor.rcWork;
    }
}

// 02 section 3.11 work-area clamp: default 760x560 DIP, minimum 640x420 DIP.
void ComputeInitialClientDip(int workWidthDip, int workHeightDip, int& widthDip,
                             int& heightDip) {
    float width = 760.0f;
    float height = 560.0f;
    if (workWidthDip < 760) {
        width = std::min<float>(static_cast<float>(workWidthDip),
                                std::max<float>(640.0f, std::min<float>(760.0f,
                                                                       static_cast<float>(workWidthDip) - 72.0f)));
    }
    if (workHeightDip < 560) {
        height = std::min<float>(static_cast<float>(workHeightDip),
                                 std::max<float>(420.0f, std::min<float>(560.0f,
                                                                        static_cast<float>(workHeightDip) - 45.0f)));
    }
    widthDip = std::max(1, static_cast<int>(std::lround(width)));
    heightDip = std::max(1, static_cast<int>(std::lround(height)));
}

// 02 section 3.11 exact regions: nav 200/180 DIP, page beside it, 32-DIP pinned footer.
Metrics ComputeMetrics(const DialogContext& context, int clientWidthPx, int clientHeightPx) {
    Metrics metrics;
    metrics.widthDip = Dip(context, clientWidthPx);
    metrics.heightDip = Dip(context, clientHeightPx);
    const bool compact = metrics.widthDip < 760 || metrics.heightDip < 560;
    metrics.pad = compact ? 12 : 16;
    metrics.navW = compact ? 180 : 200;
    metrics.footerH = kFooterHeightDip;
    metrics.footerY = metrics.heightDip - metrics.pad - metrics.footerH;
    const int gap = compact ? 24 : 8;
    metrics.navX = metrics.pad;
    metrics.navY = metrics.pad;
    metrics.navH = std::max(0, metrics.footerY - gap - metrics.navY);
    metrics.pageX = metrics.pad + metrics.navW + 16;
    metrics.pageY = metrics.pad;
    metrics.pageW = std::max(0, metrics.widthDip - metrics.pad - metrics.pageX);
    metrics.pageH = metrics.navH;
    metrics.labelW = std::min(kLabelColumnDip,
                              std::max(100, metrics.pageW - (kPagePaddingDip * 2) - 120));
    metrics.buttonW = kFooterButtonWidthDip;
    metrics.restoreX = metrics.pad;
    metrics.restoreW = kRestoreWidthDip;
    metrics.saveX = metrics.widthDip - metrics.pad - metrics.buttonW;
    metrics.cancelX = metrics.saveX - 8 - metrics.buttonW;
    metrics.errorX = metrics.restoreX + metrics.restoreW + 8;
    metrics.errorW = std::max(0, metrics.cancelX - 8 - metrics.errorX);
    return metrics;
}

int ScrollbarWidthDip(const DialogContext& context) {
    return Dip(context, GetSystemMetrics(SM_CXVSCROLL));
}

// ---------------------------------------------------------------------------------------------
// Settings <-> controls (same fields, same validation, same semantics as before)
// ---------------------------------------------------------------------------------------------

int ClientWidthDip(const DialogContext& context) {
    RECT client{};
    GetClientRect(context.hwnd, &client);
    return Dip(context, client.right - client.left);
}

void FillPolicyCombo(HWND combo, ConflictPolicy policy) {
    SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    SendMessageW(combo, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(L"Overwrite"));
    SendMessageW(combo, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(L"Skip"));
    SendMessageW(combo, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(L"Rename"));
    int index = 0;
    switch (policy) {
    case ConflictPolicy::Skip: index = 1; break;
    case ConflictPolicy::Rename: index = 2; break;
    case ConflictPolicy::Ask: // Ask has no prompt UI yet; shown as Overwrite but preserved.
    case ConflictPolicy::Overwrite:
    default: index = 0; break;
    }
    SendMessageW(combo, CB_SETCURSEL, static_cast<WPARAM>(index), 0);
}

void FillVerbosityCombo(HWND combo, int verbosity) {
    SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    for (int level = 0; level <= 3; ++level) {
        wchar_t text[8] = { 0 };
        _snwprintf_s(text, _TRUNCATE, L"%d", level);
        SendMessageW(combo, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(text));
    }
    SendMessageW(combo, CB_SETCURSEL, static_cast<WPARAM>(std::clamp(verbosity, 0, 3)), 0);
}

void SetChecked(HWND control, bool checked) {
    if (control != nullptr) {
        SendMessageW(control, BM_SETCHECK, checked ? BST_CHECKED : BST_UNCHECKED, 0);
    }
}

bool IsChecked(HWND control) {
    return control != nullptr && SendMessageW(control, BM_GETCHECK, 0, 0) == BST_CHECKED;
}

void UpdateShellStatus(DialogContext& context) {
    if (context.shellStatus == nullptr) {
        return;
    }
    SetWindowTextW(context.shellStatus,
                   ShellIntegration::IsInstalled() ? L"Explorer menu: installed"
                                                   : L"Explorer menu: not installed");
}

void ApplyToControls(DialogContext& context, const Settings& settings) {
    context.policyTouched = false;
    wchar_t text[1024] = { 0 };
    _snwprintf_s(text, _TRUNCATE, L"%d", settings.workers);
    SetWindowTextW(context.workers, text);
    _snwprintf_s(text, _TRUNCATE, L"%llu",
                 static_cast<unsigned long long>(settings.bufferBytes / (1024ull * 1024ull)));
    SetWindowTextW(context.buffer, text);
    _snwprintf_s(text, _TRUNCATE, L"%llu",
                 static_cast<unsigned long long>(settings.smallFileBytes / 1024ull));
    SetWindowTextW(context.smallFile, text);
    FillPolicyCombo(context.policy, settings.defaultConflictPolicy);
    SetChecked(context.verify, settings.verifyByDefault);
    SetChecked(context.timestamps, settings.preserveTimestamps);
    SetChecked(context.attributes, settings.preserveAttributes);
    SetChecked(context.acl, settings.preserveAcl);
    SetChecked(context.ownerCheck, settings.preserveOwner);
    SetChecked(context.minimize, settings.minimizeToTray);
    SetChecked(context.closeToTray, settings.closeToTray);
    SetChecked(context.notifications, settings.showNotifications);
    SetChecked(context.checkUpdates, settings.checkForUpdates);
    SetWindowTextW(context.logPath, settings.logPath.c_str());
    FillVerbosityCombo(context.logVerbosity, settings.logVerbosity);
    _snwprintf_s(text, _TRUNCATE, L"%d", settings.retryCount);
    SetWindowTextW(context.retry, text);
    _snwprintf_s(text, _TRUNCATE, L"%u", settings.networkTimeoutMs / 1000u);
    SetWindowTextW(context.timeout, text);
    SetWindowTextW(context.feedUrl, settings.updateFeedUrl.c_str());
    UpdateShellStatus(context);
}

bool ParseIntText(HWND edit, const wchar_t* label, int minValue, int maxValue, int& value,
                  std::wstring& error) {
    wchar_t text[64] = { 0 };
    GetWindowTextW(edit, text, 63);
    wchar_t* start = text;
    while (*start == L' ' || *start == L'\t') {
        ++start;
    }
    wchar_t* endPointer = nullptr;
    errno = 0;
    const long parsed = wcstol(start, &endPointer, 10);
    while (endPointer != nullptr && (*endPointer == L' ' || *endPointer == L'\t')) {
        ++endPointer;
    }
    if (errno != 0 || endPointer == start || endPointer == nullptr || *endPointer != L'\0' ||
        parsed < minValue || parsed > maxValue) {
        error = std::wstring(L"'") + label + L"' must be a number between " +
                std::to_wstring(minValue) + L" and " + std::to_wstring(maxValue) + L".";
        return false;
    }
    value = static_cast<int>(parsed);
    return true;
}

bool ReadControls(DialogContext& context, Settings& out, std::wstring& error) {
    Settings result = context.working;
    int workers = result.workers;
    if (!ParseIntText(context.workers, L"Workers", 0, 32, workers, error)) {
        return false;
    }
    int bufferMiB = 1;
    if (!ParseIntText(context.buffer, L"Buffer size (MiB)", 1, 16, bufferMiB, error)) {
        return false;
    }
    int smallKiB = 256;
    if (!ParseIntText(context.smallFile, L"Small-file threshold (KiB)", 0, 16384, smallKiB,
                      error)) {
        return false;
    }
    int verbosity = 0;
    const LRESULT verbosityIndex = SendMessageW(context.logVerbosity, CB_GETCURSEL, 0, 0);
    if (verbosityIndex >= 0 && verbosityIndex <= 3) {
        verbosity = static_cast<int>(verbosityIndex);
    }
    int retryCount = result.retryCount;
    if (!ParseIntText(context.retry, L"Retry count", 0, 10, retryCount, error)) {
        return false;
    }
    int timeoutSeconds = 30;
    if (!ParseIntText(context.timeout, L"Network timeout (seconds)", 1, 600, timeoutSeconds,
                      error)) {
        return false;
    }

    result.workers = workers;
    result.bufferBytes = static_cast<uint64_t>(bufferMiB) * 1024ull * 1024ull;
    result.smallFileBytes = static_cast<uint64_t>(smallKiB) * 1024ull;
    // A persisted "ask" policy is preserved unless the user actually changes the combo (PH2-12).
    if (context.policyTouched) {
        const LRESULT policyIndex = SendMessageW(context.policy, CB_GETCURSEL, 0, 0);
        switch (policyIndex) {
        case 1: result.defaultConflictPolicy = ConflictPolicy::Skip; break;
        case 2: result.defaultConflictPolicy = ConflictPolicy::Rename; break;
        default: result.defaultConflictPolicy = ConflictPolicy::Overwrite; break;
        }
    }
    result.verifyByDefault = IsChecked(context.verify);
    result.preserveTimestamps = IsChecked(context.timestamps);
    result.preserveAttributes = IsChecked(context.attributes);
    result.preserveAcl = IsChecked(context.acl);
    result.preserveOwner = IsChecked(context.ownerCheck);
    result.minimizeToTray = IsChecked(context.minimize);
    result.closeToTray = IsChecked(context.closeToTray);
    result.showNotifications = IsChecked(context.notifications);
    result.checkForUpdates = IsChecked(context.checkUpdates);
    result.logVerbosity = verbosity;
    result.retryCount = retryCount;
    result.networkTimeoutMs = static_cast<uint32_t>(timeoutSeconds) * 1000u;

    wchar_t logPath[1024] = { 0 };
    GetWindowTextW(context.logPath, logPath, 1023);
    result.logPath = logPath;
    wchar_t feedUrl[1024] = { 0 };
    GetWindowTextW(context.feedUrl, feedUrl, 1023);
    result.updateFeedUrl = feedUrl;
    // The persisted sound field is intentionally not exposed: the app has no sound support.
    result.soundEnabled = false;

    result.Clamp();
    out = result;
    return true;
}

// ---------------------------------------------------------------------------------------------
// Child creation / layout
// ---------------------------------------------------------------------------------------------

HWND CreateChild(DialogContext& context, HWND parent, const wchar_t* className,
                 const wchar_t* text, DWORD style, int xDip, int yDip, int widthDip,
                 int heightDip, int id, HFONT font) {
    HWND control = CreateWindowExW(
        0, className, text, WS_CHILD | WS_VISIBLE | style, Px(context, xDip), Px(context, yDip),
        Px(context, widthDip), Px(context, heightDip), parent,
        reinterpret_cast<HMENU>(static_cast<INT_PTR>(id)), context.instance, nullptr);
    if (control != nullptr && font != nullptr) {
        SendMessageW(control, WM_SETFONT, reinterpret_cast<WPARAM>(font), TRUE);
    }
    return control;
}

void AddTooltip(DialogContext& context, HWND control) {
    if (context.tooltip == nullptr || control == nullptr) {
        return;
    }
    TOOLINFOW tool{};
    tool.cbSize = sizeof(tool);
    tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
    tool.hwnd = context.hwnd;
    tool.uId = reinterpret_cast<UINT_PTR>(control);
    tool.lpszText = const_cast<LPWSTR>(LPSTR_TEXTCALLBACKW);
    SendMessageW(context.tooltip, TTM_ADDTOOLW, 0, reinterpret_cast<LPARAM>(&tool));
}

HWND CreatePageControl(DialogContext& context, int page, FieldKind kind, FontKind fontKind,
                       const wchar_t* className, const wchar_t* text, DWORD style, int topDip,
                       int heightDip, int widthDip, int id) {
    const HFONT font = fontKind == FontKind::Section
                           ? context.sectionFont
                           : (fontKind == FontKind::Caption ? context.captionFont
                                                            : context.bodyFont);
    HWND control = CreateChild(context, context.page, className, text, style,
                               kPagePaddingDip, topDip, widthDip > 0 ? widthDip : 200, heightDip,
                               id, font);
    if (control != nullptr) {
        PageControl record;
        record.hwnd = control;
        record.page = page;
        record.kind = kind;
        record.topDip = topDip;
        record.heightDip = heightDip;
        record.widthDip = widthDip;
        record.font = fontKind;
        context.pageControls.push_back(record);
        if (kind == FieldKind::Section || kind == FieldKind::Label ||
            kind == FieldKind::Caption) {
            AddTooltip(context, control);
        }
    }
    return control;
}

void AddSection(DialogContext& context, int page, const wchar_t* text, int& y) {
    CreatePageControl(context, page, FieldKind::Section, FontKind::Section, L"STATIC", text,
                      SS_LEFT | SS_CENTERIMAGE, y, kSectionHeightDip, 0, 0);
    y += kSectionHeightDip + kSectionGapDip;
}

void AddLabel(DialogContext& context, int page, const wchar_t* text, int y) {
    CreatePageControl(context, page, FieldKind::Label, FontKind::Body, L"STATIC", text,
                      SS_LEFT | SS_CENTERIMAGE, y + 2, 36, kLabelColumnDip, 0);
}

void AddFieldRow(DialogContext& context, int page, int& y, const wchar_t* label,
                 HWND& target, const wchar_t* className, const wchar_t* value, DWORD style,
                 int widthDip, int id, int heightDip) {
    AddLabel(context, page, label, y);
    target = CreatePageControl(context, page, FieldKind::Field, FontKind::Body, className, value,
                               style, y + 4, heightDip, widthDip, id);
    y += kRowHeightDip;
}

void AddFullFieldRow(DialogContext& context, int page, int& y, const wchar_t* label,
                     HWND& target, DWORD style, int id) {
    AddLabel(context, page, label, y);
    target = CreatePageControl(context, page, FieldKind::FullField, FontKind::Body, L"EDIT", L"",
                               style, y + 4, kControlHeightDip, 0, id);
    y += kRowHeightDip;
    AddTooltip(context, target);
}

void AddCheckRow(DialogContext& context, int page, int& y, const wchar_t* label, HWND& target,
                 int id) {
    target = CreatePageControl(context, page, FieldKind::Check, FontKind::Body, L"BUTTON", label,
                               BS_AUTOCHECKBOX | WS_TABSTOP, y + 4, kControlHeightDip, 0, id);
    y += kRowHeightDip;
}

void BuildPageControls(DialogContext& context) {
    // Each page starts at the page padding; pages are created in nav order so the native tab
    // order is nav -> page controls (top to bottom) -> footer buttons.
    auto finishPage = [&context](int page, int y) {
        context.pageContentBottom[page] = y + kPagePaddingDip;
    };

    // ---- General (page 601 adapted): workers, buffer, small-file threshold, policy ----
    int page = kPageGeneral;
    int y = kPagePaddingDip;
    AddSection(context, page, L"General", y);
    AddFieldRow(context, page, y, L"Workers (0 = Auto)", context.workers, L"EDIT", L"0",
                WS_BORDER | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 64, kIdWorkers,
                kControlHeightDip);
    AddFieldRow(context, page, y, L"Buffer size (MiB)", context.buffer, L"EDIT", L"1",
                WS_BORDER | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 64, kIdBuffer,
                kControlHeightDip);
    AddFieldRow(context, page, y, L"Small-file threshold (KiB)", context.smallFile, L"EDIT",
                L"256", WS_BORDER | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 64, kIdSmallFile,
                kControlHeightDip);
    AddFieldRow(context, page, y, L"Default conflict policy", context.policy, L"COMBOBOX", L"",
                CBS_DROPDOWNLIST | WS_VSCROLL | WS_TABSTOP, 180, kIdPolicy, 200);
    finishPage(page, y);

    // ---- Transfer (pages 602/605/611/612 adapted): retry, timeout, verify, metadata ----
    page = kPageTransfer;
    y = kPagePaddingDip;
    AddSection(context, page, L"Transfer", y);
    AddFieldRow(context, page, y, L"Retry count", context.retry, L"EDIT", L"3",
                WS_BORDER | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 64, kIdRetry,
                kControlHeightDip);
    AddFieldRow(context, page, y, L"Network timeout (seconds)", context.timeout, L"EDIT", L"30",
                WS_BORDER | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 96, kIdTimeout,
                kControlHeightDip);
    AddCheckRow(context, page, y, L"Verify after copy (SHA-256)", context.verify, kIdVerify);
    AddCheckRow(context, page, y, L"Preserve timestamps", context.timestamps, kIdTimestamps);
    AddCheckRow(context, page, y, L"Preserve attributes", context.attributes, kIdAttributes);
    finishPage(page, y);

    // ---- Behavior (page 609 adapted): tray behavior and notifications ----
    page = kPageBehavior;
    y = kPagePaddingDip;
    AddSection(context, page, L"Behavior", y);
    AddCheckRow(context, page, y, L"Minimize to tray", context.minimize, kIdMinimize);
    AddCheckRow(context, page, y, L"Close to tray", context.closeToTray, kIdCloseToTray);
    AddCheckRow(context, page, y, L"Show notifications", context.notifications, kIdNotifications);
    finishPage(page, y);

    // ---- Integration (page 608 adapted): install/remove Explorer menu + status ----
    page = kPageIntegration;
    y = kPagePaddingDip;
    AddSection(context, page, L"Integration", y);
    context.installButton = CreatePageControl(
        context, page, FieldKind::ButtonA, FontKind::Body, L"BUTTON", L"Install Explorer menu",
        BS_PUSHBUTTON | WS_TABSTOP, y + 4, kControlHeightDip, 180, kIdInstallShell);
    context.removeButton = CreatePageControl(
        context, page, FieldKind::ButtonB, FontKind::Body, L"BUTTON", L"Remove Explorer menu",
        BS_PUSHBUTTON | WS_TABSTOP, y + 4, kControlHeightDip, 180, kIdRemoveShell);
    y += kRowHeightDip;
    context.shellStatus = CreatePageControl(
        context, page, FieldKind::Caption, FontKind::Caption, L"STATIC", L"", SS_LEFT,
        y, 18, 0, 0);
    y += 18 + kSectionGapDip;
    finishPage(page, y);

    // ---- Updates (page 610 adapted): feed URL and startup check ----
    page = kPageUpdates;
    y = kPagePaddingDip;
    AddSection(context, page, L"Updates", y);
    AddFullFieldRow(context, page, y, L"Update feed URL", context.feedUrl,
                    WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL, kIdFeedUrl);
    AddCheckRow(context, page, y, L"Check for updates on startup", context.checkUpdates,
                kIdCheckUpdates);
    finishPage(page, y);

    // ---- Advanced (page 607 adapted): log path/verbosity, ACL/owner ----
    page = kPageAdvanced;
    y = kPagePaddingDip;
    AddSection(context, page, L"Advanced", y);
    AddFullFieldRow(context, page, y, L"Log path", context.logPath,
                    WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL, kIdLogPath);
    AddFieldRow(context, page, y, L"Log verbosity", context.logVerbosity, L"COMBOBOX", L"",
                CBS_DROPDOWNLIST | WS_VSCROLL | WS_TABSTOP, 80, kIdLogVerbosity, 200);
    AddCheckRow(context, page, y, L"Preserve ACL", context.acl, kIdAcl);
    AddCheckRow(context, page, y, L"Preserve owner", context.ownerCheck, kIdOwner);
    finishPage(page, y);
}

void ApplyFonts(DialogContext& context) {
    for (const PageControl& record : context.pageControls) {
        HFONT font = record.font == FontKind::Section
                         ? context.sectionFont
                         : (record.font == FontKind::Caption ? context.captionFont
                                                             : context.bodyFont);
        if (font != nullptr) {
            SendMessageW(record.hwnd, WM_SETFONT, reinterpret_cast<WPARAM>(font), TRUE);
        }
    }
    HWND buttons[] = { context.restoreButton, context.saveButton, context.cancelButton };
    for (HWND button : buttons) {
        if (button != nullptr && context.bodyFont != nullptr) {
            SendMessageW(button, WM_SETFONT, reinterpret_cast<WPARAM>(context.bodyFont), TRUE);
        }
    }
    if (context.errorLabel != nullptr && context.captionFont != nullptr) {
        SendMessageW(context.errorLabel, WM_SETFONT,
                     reinterpret_cast<WPARAM>(context.captionFont), TRUE);
    }
    if (context.nav != nullptr) {
        SendMessageW(context.nav, LB_SETITEMHEIGHT, 0, Px(context, kNavItemHeightDip));
    }
}

void LayoutPageControls(DialogContext& context, const Metrics& metrics, bool scrollbarVisible) {
    const int scrollbarDip = scrollbarVisible ? ScrollbarWidthDip(context) : 0;
    const int contentLeft = kPagePaddingDip;
    const int fieldX = contentLeft + metrics.labelW + kLabelGapDip;
    const int contentRight = std::max(fieldX + 40, metrics.pageW - kPagePaddingDip - scrollbarDip);
    const int fullWidth = std::max(40, contentRight - fieldX);
    const int rowWidth = std::max(80, metrics.pageW - (kPagePaddingDip * 2) - scrollbarDip);

    for (const PageControl& record : context.pageControls) {
        if (record.page != context.pageIndex) {
            ShowWindow(record.hwnd, SW_HIDE);
            continue;
        }
        ShowWindow(record.hwnd, SW_SHOW);
        int x = contentLeft;
        int width = rowWidth;
        switch (record.kind) {
        case FieldKind::Section:
            width = rowWidth;
            break;
        case FieldKind::Label:
            width = metrics.labelW;
            break;
        case FieldKind::Field:
            x = fieldX;
            width = record.widthDip > 0 ? record.widthDip : fullWidth;
            break;
        case FieldKind::FullField:
            x = fieldX;
            width = fullWidth;
            break;
        case FieldKind::Check:
            width = rowWidth;
            break;
        case FieldKind::ButtonA:
            x = contentLeft;
            width = std::min(180, std::max(80, (rowWidth - kLabelGapDip) / 2));
            break;
        case FieldKind::ButtonB:
            x = contentLeft + std::min(180, std::max(80, (rowWidth - kLabelGapDip) / 2)) +
                kLabelGapDip;
            width = std::min(180, std::max(80, (rowWidth - kLabelGapDip) / 2));
            break;
        case FieldKind::Caption:
            width = rowWidth;
            break;
        }
        const int pixelX = Px(context, x);
        const int pixelY = Px(context, record.topDip) - context.scrollPx;
        const int pixelW = std::max(1, Px(context, width));
        const int pixelH = std::max(1, Px(context, record.heightDip));
        SetWindowPos(record.hwnd, nullptr, pixelX, pixelY, pixelW, pixelH,
                     SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

void LayoutFooter(DialogContext& context, const Metrics& metrics) {
    SetWindowPos(context.restoreButton, nullptr, Px(context, metrics.restoreX),
                 Px(context, metrics.footerY), Px(context, metrics.restoreW),
                 Px(context, metrics.footerH), SWP_NOZORDER | SWP_NOACTIVATE);
    SetWindowPos(context.saveButton, nullptr, Px(context, metrics.saveX),
                 Px(context, metrics.footerY), Px(context, metrics.buttonW),
                 Px(context, metrics.footerH), SWP_NOZORDER | SWP_NOACTIVATE);
    SetWindowPos(context.cancelButton, nullptr, Px(context, metrics.cancelX),
                 Px(context, metrics.footerY), Px(context, metrics.buttonW),
                 Px(context, metrics.footerH), SWP_NOZORDER | SWP_NOACTIVATE);
    SetWindowPos(context.errorLabel, nullptr, Px(context, metrics.errorX),
                 Px(context, metrics.footerY), Px(context, metrics.errorW),
                 Px(context, metrics.footerH), SWP_NOZORDER | SWP_NOACTIVATE);
}

void Relayout(DialogContext& context) {
    if (context.hwnd == nullptr || context.page == nullptr) {
        return;
    }
    RECT client{};
    GetClientRect(context.hwnd, &client);
    const Metrics metrics = ComputeMetrics(context, client.right - client.left,
                                            client.bottom - client.top);
    context.layout = metrics;
    SetWindowPos(context.nav, nullptr, Px(context, metrics.navX), Px(context, metrics.navY),
                 Px(context, metrics.navW), Px(context, metrics.navH),
                 SWP_NOZORDER | SWP_NOACTIVATE);
    SetWindowPos(context.page, nullptr, Px(context, metrics.pageX), Px(context, metrics.pageY),
                 Px(context, metrics.pageW), Px(context, metrics.pageH),
                 SWP_NOZORDER | SWP_NOACTIVATE);
    LayoutFooter(context, metrics);

    const int pageClientPx = Px(context, metrics.pageH);
    const int contentPx = Px(context, context.pageContentBottom[context.pageIndex]);
    const int maxScroll = std::max(0, contentPx - pageClientPx);
    const bool needScroll = maxScroll > 0;
    context.scrollPx = std::clamp(context.scrollPx, 0, maxScroll);
    SCROLLINFO info{};
    info.cbSize = sizeof(info);
    info.fMask = SIF_RANGE | SIF_PAGE | SIF_POS;
    info.nMin = 0;
    // Native scrollbar semantics: the thumb can reach nMax - nPage + 1, i.e. maxScroll.
    info.nMax = std::max(0, contentPx - 1);
    info.nPage = static_cast<UINT>(std::max(0, pageClientPx));
    info.nPos = context.scrollPx;
    SetScrollInfo(context.page, SB_VERT, &info, TRUE);
    ShowScrollBar(context.page, SB_VERT, needScroll ? TRUE : FALSE);

    LayoutPageControls(context, metrics, needScroll);
    InvalidateRect(context.page, nullptr, TRUE);
}

void ScrollPage(DialogContext& context, int newPosition) {
    RECT client{};
    GetClientRect(context.hwnd, &client);
    const Metrics metrics = ComputeMetrics(context, client.right - client.left,
                                            client.bottom - client.top);
    const int pageClientPx = Px(context, metrics.pageH);
    const int contentPx = Px(context, context.pageContentBottom[context.pageIndex]);
    const int maxScroll = std::max(0, contentPx - pageClientPx);
    const int clamped = std::clamp(newPosition, 0, maxScroll);
    if (clamped == context.scrollPx) {
        return;
    }
    context.scrollPx = clamped;
    SCROLLINFO info{};
    info.cbSize = sizeof(info);
    info.fMask = SIF_POS;
    info.nPos = clamped;
    SetScrollInfo(context.page, SB_VERT, &info, TRUE);
    LayoutPageControls(context, metrics, maxScroll > 0);
    InvalidateRect(context.page, nullptr, TRUE);
}

void SwitchPage(DialogContext& context, int page) {
    if (page < 0 || page >= kPageCount || page == context.pageIndex) {
        return;
    }
    context.pageIndex = page;
    context.scrollPx = 0;
    if (context.errorLabel != nullptr) {
        ShowWindow(context.errorLabel, SW_HIDE);
    }
    Relayout(context);
    InvalidateRect(context.nav, nullptr, TRUE);
}

void SetError(DialogContext& context, const std::wstring& text) {
    if (context.errorLabel == nullptr) {
        return;
    }
    SetWindowTextW(context.errorLabel, text.c_str());
    ShowWindow(context.errorLabel, SW_SHOW);
    InvalidateRect(context.errorLabel, nullptr, TRUE);
}

void ClearError(DialogContext& context) {
    if (context.errorLabel != nullptr) {
        ShowWindow(context.errorLabel, SW_HIDE);
        SetWindowTextW(context.errorLabel, L"");
    }
}

void HandleShellAction(DialogContext& context, bool install) {
    std::wstring error;
    const bool ok = install ? ShellIntegration::Install(&error)
                            : ShellIntegration::Uninstall(&error);
    if (!ok) {
        MessageBoxW(context.hwnd, error.empty() ? L"Shell integration failed." : error.c_str(),
                    L"SuperCopy Settings", MB_OK);
        return;
    }
    UpdateShellStatus(context);
    MessageBoxW(context.hwnd,
                install ? L"Explorer integration installed.\n\n"
                          L"If Explorer was already open, the context menu appears on the next "
                          L"right-click."
                        : L"Explorer integration removed.",
                L"SuperCopy Settings", MB_OK);
}

void HandleCommand(DialogContext& context, int id) {
    if (id == kIdInstallShell) {
        HandleShellAction(context, true);
        return;
    }
    if (id == kIdRemoveShell) {
        HandleShellAction(context, false);
        return;
    }
    if (id == kIdRestore) {
        ApplyToControls(context, Settings::Defaults());
        ClearError(context);
        return;
    }
    if (id == IDOK) {
        Settings result;
        std::wstring error;
        if (!ReadControls(context, result, error)) {
            SetError(context, error);
            return;
        }
        context.result = result;
        context.accepted = true;
        DestroyWindow(context.hwnd);
        return;
    }
    if (id == IDCANCEL) {
        DestroyWindow(context.hwnd);
    }
}

// Enter activates a focused push button (Restore/Install/Remove/Cancel/Save) instead of the
// default Save action; checkboxes are not push buttons and keep the Save default (PH2B-9).
bool ActivateFocusedPushButton(HWND dialog) {
    HWND focus = GetFocus();
    if (focus == nullptr || GetParent(focus) != dialog) {
        return false;
    }
    wchar_t className[64] = { 0 };
    if (GetClassNameW(focus, className, 64) <= 0 || _wcsicmp(className, L"Button") != 0) {
        return false;
    }
    const LONG_PTR style = GetWindowLongPtrW(focus, GWL_STYLE);
    const LONG_PTR type = style & BS_TYPEMASK;
    if (type != BS_PUSHBUTTON && type != BS_DEFPUSHBUTTON) {
        return false;
    }
    SendMessageW(focus, BM_CLICK, 0, 0);
    return true;
}

// ---------------------------------------------------------------------------------------------
// Navigation list (owner-drawn native listbox: token colors, native selection/focus)
// ---------------------------------------------------------------------------------------------

void InvalidateNavItem(DialogContext& context, int index) {
    if (context.nav == nullptr || index < 0 || index >= kPageCount) {
        return;
    }
    RECT rect{};
    if (SendMessageW(context.nav, LB_GETITEMRECT, static_cast<WPARAM>(index),
                     reinterpret_cast<LPARAM>(&rect)) != LB_ERR) {
        InvalidateRect(context.nav, &rect, FALSE);
    }
}

void DrawNavItem(DialogContext& context, DRAWITEMSTRUCT& item) {
    if (item.hDC == nullptr || item.itemID == static_cast<UINT>(-1)) {
        return;
    }
    const bool selected = (item.itemState & ODS_SELECTED) != 0;
    const bool hover = !selected && static_cast<int>(item.itemID) == context.navHover;
    FillRect(item.hDC, &item.rcItem,
             selected ? context.accentSubtleBrush
                      : (hover ? context.sunkenBrush : context.canvasBrush));
    if (selected) {
        RECT bar = item.rcItem;
        bar.right = bar.left + Px(context, 3);
        FillRect(item.hDC, &bar, context.accentBrush);
    }
    wchar_t text[64] = { 0 };
    SendMessageW(context.nav, LB_GETTEXT, item.itemID, reinterpret_cast<LPARAM>(text));
    SetBkMode(item.hDC, TRANSPARENT);
    SetTextColor(item.hDC, selected ? context.selectedText : context.textPrimary);
    HFONT previous = static_cast<HFONT>(SelectObject(item.hDC, context.strongFont));
    RECT textRect = item.rcItem;
    textRect.left += Px(context, 16);
    textRect.right -= Px(context, 8);
    DrawTextW(item.hDC, text, -1, &textRect,
              DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
    if (previous != nullptr) {
        SelectObject(item.hDC, previous);
    }
    if ((item.itemState & ODS_FOCUS) != 0) {
        RECT focus = item.rcItem;
        InflateRect(&focus, -Px(context, 2), -Px(context, 2));
        DrawFocusRect(item.hDC, &focus);
    }
}

LRESULT CALLBACK NavSubclassProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam,
                                 UINT_PTR /*subclassId*/, DWORD_PTR refData) {
    auto* context = reinterpret_cast<DialogContext*>(refData);
    if (context != nullptr) {
        switch (message) {
        case WM_MOUSEMOVE: {
            POINT point{ GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam) };
            const LRESULT result =
                SendMessageW(hwnd, LB_ITEMFROMPOINT, 0, MAKELPARAM(point.x, point.y));
            const int index = HIWORD(result) == 0 ? static_cast<int>(LOWORD(result)) : -1;
            if (index != context->navHover) {
                const int previous = context->navHover;
                context->navHover = index;
                InvalidateNavItem(*context, previous);
                InvalidateNavItem(*context, index);
            }
            if (!context->navTracking) {
                TRACKMOUSEEVENT track{};
                track.cbSize = sizeof(track);
                track.dwFlags = TME_LEAVE;
                track.hwndTrack = hwnd;
                context->navTracking = TrackMouseEvent(&track) != FALSE;
            }
            break;
        }
        case WM_MOUSELEAVE:
            context->navTracking = false;
            if (context->navHover >= 0) {
                const int previous = context->navHover;
                context->navHover = -1;
                InvalidateNavItem(*context, previous);
            }
            break;
        case WM_ERASEBKGND: {
            RECT client{};
            GetClientRect(hwnd, &client);
            FillRect(reinterpret_cast<HDC>(wParam), &client, context->canvasBrush);
            return 1;
        }
        default:
            break;
        }
    }
    return DefSubclassProc(hwnd, message, wParam, lParam);
}

// ---------------------------------------------------------------------------------------------
// Page window (native child host with a vertical scrollbar)
// ---------------------------------------------------------------------------------------------

LRESULT CALLBACK PageWndProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam) {
    DialogContext* context =
        reinterpret_cast<DialogContext*>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (message == WM_NCCREATE) {
        auto* create = reinterpret_cast<CREATESTRUCTW*>(lParam);
        context = static_cast<DialogContext*>(create->lpCreateParams);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(context));
    }
    if (context == nullptr) {
        return DefWindowProcW(hwnd, message, wParam, lParam);
    }
    switch (message) {
    case WM_ERASEBKGND: {
        RECT client{};
        GetClientRect(hwnd, &client);
        FillRect(reinterpret_cast<HDC>(wParam), &client, context->canvasBrush);
        return 1;
    }
    case WM_PAINT: {
        PAINTSTRUCT paint{};
        HDC dc = BeginPaint(hwnd, &paint);
        RECT client{};
        GetClientRect(hwnd, &client);
        FillRect(dc, &client, context->canvasBrush);
        PaintRoundedCard(dc, client, Px(*context, 8), Px(*context, 1), context->surfaceBrush,
                         context->borderColor);
        EndPaint(hwnd, &paint);
        return 0;
    }
    case WM_CTLCOLORSTATIC: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        const HWND child = reinterpret_cast<HWND>(lParam);
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(theme::kSurface));
        SetTextColor(dc, child == context->shellStatus ? context->textSecondary
                                                       : context->textPrimary);
        return reinterpret_cast<LRESULT>(context->surfaceBrush);
    }
    case WM_CTLCOLOREDIT: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(theme::kSurface));
        SetTextColor(dc, context->textPrimary);
        return reinterpret_cast<LRESULT>(context->surfaceBrush);
    }
    case WM_CTLCOLORBTN:
    case WM_CTLCOLORLISTBOX: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(theme::kSurface));
        return reinterpret_cast<LRESULT>(context->surfaceBrush);
    }
    case WM_COMMAND:
        // Page children report to the page; forward to the dialog that owns the model.
        SendMessageW(GetParent(hwnd), WM_COMMAND, wParam, lParam);
        return 0;
    case WM_VSCROLL: {
        SCROLLINFO info{};
        info.cbSize = sizeof(info);
        info.fMask = SIF_ALL;
        GetScrollInfo(hwnd, SB_VERT, &info);
        int position = context->scrollPx;
        switch (LOWORD(wParam)) {
        case SB_LINEUP: position -= Px(*context, kScrollLineDip); break;
        case SB_LINEDOWN: position += Px(*context, kScrollLineDip); break;
        case SB_PAGEUP: position -= static_cast<int>(info.nPage); break;
        case SB_PAGEDOWN: position += static_cast<int>(info.nPage); break;
        case SB_THUMBPOSITION:
        case SB_THUMBTRACK: position = info.nTrackPos; break;
        case SB_TOP: position = 0; break;
        case SB_BOTTOM:
            position = std::max(0, info.nMax - static_cast<int>(info.nPage) + 1);
            break;
        default: break;
        }
        ScrollPage(*context, position);
        return 0;
    }
    case WM_MOUSEWHEEL: {
        const int delta = GET_WHEEL_DELTA_WPARAM(wParam);
        ScrollPage(*context, context->scrollPx - (delta / WHEEL_DELTA) * Px(*context, 120));
        return 0;
    }
    default:
        break;
    }
    return DefWindowProcW(hwnd, message, wParam, lParam);
}

// ---------------------------------------------------------------------------------------------
// Dialog window
// ---------------------------------------------------------------------------------------------

void HandleDialogMinMax(DialogContext& context, MINMAXINFO* info) {
    if (info == nullptr) {
        return;
    }
    RECT work{};
    GetWorkAreaPx(context.owner != nullptr ? context.owner : context.hwnd, work);
    const int workWidthDip = Dip(context, static_cast<int>(work.right - work.left));
    const int workHeightDip = Dip(context, static_cast<int>(work.bottom - work.top));
    const int minClientW = Px(context, std::min(640, std::max(1, workWidthDip)));
    const int minClientH = Px(context, std::min(420, std::max(1, workHeightDip)));
    RECT window{ 0, 0, minClientW, minClientH };
    const DWORD style = static_cast<DWORD>(GetWindowLongW(context.hwnd, GWL_STYLE));
    const DWORD exStyle = static_cast<DWORD>(GetWindowLongW(context.hwnd, GWL_EXSTYLE));
    AdjustWindowRectEx(&window, style, FALSE, exStyle);
    info->ptMinTrackSize.x = window.right - window.left;
    info->ptMinTrackSize.y = window.bottom - window.top;
}

void HandleDpiChanged(DialogContext& context, UINT newDpi, const RECT* suggested) {
    if (newDpi == 0 || suggested == nullptr) {
        return;
    }
    context.dpi = newDpi;
    context.scrollPx = 0;
    CreateFonts(context);
    ApplyFonts(context);
    int width = suggested->right - suggested->left;
    int height = suggested->bottom - suggested->top;
    RECT work{};
    GetWorkAreaPx(context.owner != nullptr ? context.owner : context.hwnd, work);
    width = std::min(width, static_cast<int>(work.right - work.left));
    height = std::min(height, static_cast<int>(work.bottom - work.top));
    MINMAXINFO minimum{};
    HandleDialogMinMax(context, &minimum);
    width = std::max(width, static_cast<int>(minimum.ptMinTrackSize.x));
    height = std::max(height, static_cast<int>(minimum.ptMinTrackSize.y));
    int left = std::clamp(static_cast<int>(suggested->left), static_cast<int>(work.left),
                          std::max(static_cast<int>(work.left),
                                   static_cast<int>(work.right) - width));
    int top = std::clamp(static_cast<int>(suggested->top), static_cast<int>(work.top),
                         std::max(static_cast<int>(work.top),
                                  static_cast<int>(work.bottom) - height));
    SetWindowPos(context.hwnd, nullptr, left, top, width, height,
                 SWP_NOZORDER | SWP_NOACTIVATE);
    Relayout(context);
}

LRESULT CALLBACK SettingsWndProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam) {
    DialogContext* context =
        reinterpret_cast<DialogContext*>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (message == WM_NCCREATE) {
        auto* create = reinterpret_cast<CREATESTRUCTW*>(lParam);
        context = static_cast<DialogContext*>(create->lpCreateParams);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(context));
        if (context != nullptr) {
            context->hwnd = hwnd;
        }
    }
    if (context == nullptr) {
        return DefWindowProcW(hwnd, message, wParam, lParam);
    }
    switch (message) {
    case WM_ERASEBKGND: {
        RECT client{};
        GetClientRect(hwnd, &client);
        FillRect(reinterpret_cast<HDC>(wParam), &client, context->canvasBrush);
        return 1;
    }
    case WM_PAINT: {
        PAINTSTRUCT paint{};
        HDC dc = BeginPaint(hwnd, &paint);
        RECT client{};
        GetClientRect(hwnd, &client);
        FillRect(dc, &client, context->canvasBrush);
        // Footer chrome: a token surface card behind the pinned native Restore/Save/Cancel row
        // (radius.lg=8, 1-DIP borderSubtle), matching the page host without rewriting controls.
        const Metrics& layout = context->layout;
        if (layout.footerH > 0) {
            RECT footer{ Px(*context, layout.pad), Px(*context, layout.footerY),
                         Px(*context, layout.widthDip - layout.pad),
                         Px(*context, layout.footerY + layout.footerH) };
            PaintRoundedCard(dc, footer, Px(*context, 8), Px(*context, 1),
                             context->surfaceBrush, context->borderColor);
        }
        EndPaint(hwnd, &paint);
        return 0;
    }
    case WM_CTLCOLORSTATIC: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        const HWND child = reinterpret_cast<HWND>(lParam);
        const bool onFooterCard = child == context->errorLabel;
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(onFooterCard ? theme::kSurface
                                                                       : theme::kCanvas));
        SetTextColor(dc, onFooterCard ? context->danger : context->textPrimary);
        return reinterpret_cast<LRESULT>(onFooterCard ? context->surfaceBrush
                                                      : context->canvasBrush);
    }
    case WM_CTLCOLORLISTBOX: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(theme::kCanvas));
        return reinterpret_cast<LRESULT>(context->canvasBrush);
    }
    case WM_CTLCOLORBTN: {
        HDC dc = reinterpret_cast<HDC>(wParam);
        SetBkColor(dc, context->highContrast ? GetSysColor(COLOR_WINDOW)
                                             : ToColorRef(theme::kCanvas));
        return reinterpret_cast<LRESULT>(context->canvasBrush);
    }
    case WM_DRAWITEM: {
        auto* item = reinterpret_cast<DRAWITEMSTRUCT*>(lParam);
        if (item != nullptr && item->hwndItem == context->nav) {
            DrawNavItem(*context, *item);
            return TRUE;
        }
        break;
    }
    case WM_NOTIFY: {
        auto* header = reinterpret_cast<NMHDR*>(lParam);
        if (header != nullptr && header->code == TTN_GETDISPINFOW) {
            auto* display = reinterpret_cast<NMTTDISPINFOW*>(lParam);
            const HWND tool = reinterpret_cast<HWND>(
                static_cast<UINT_PTR>(display->hdr.idFrom));
            context->tooltipBuffer[0] = L'\0';
            if (tool != nullptr) {
                GetWindowTextW(tool, context->tooltipBuffer, 1023);
            }
            display->lpszText = context->tooltipBuffer;
            display->hinst = nullptr;
            return 0;
        }
        break;
    }
    case WM_COMMAND: {
        const int id = static_cast<int>(LOWORD(wParam));
        const int notification = HIWORD(wParam);
        if (id == kIdNav && notification == LBN_SELCHANGE) {
            const LRESULT selection = SendMessageW(context->nav, LB_GETCURSEL, 0, 0);
            if (selection != LB_ERR) {
                SwitchPage(*context, static_cast<int>(selection));
            }
            return 0;
        }
        if (id == kIdPolicy && notification == CBN_SELCHANGE) {
            context->policyTouched = true;
        }
        if (notification == EN_CHANGE) {
            ClearError(*context);
        }
        HandleCommand(*context, id);
        return 0;
    }
    case WM_KEYDOWN:
        if (wParam == VK_RETURN) {
            if (!ActivateFocusedPushButton(hwnd)) {
                HandleCommand(*context, IDOK);
            }
            return 0;
        }
        if (wParam == VK_ESCAPE) {
            HandleCommand(*context, IDCANCEL);
            return 0;
        }
        break;
    case WM_GETMINMAXINFO:
        HandleDialogMinMax(*context, reinterpret_cast<MINMAXINFO*>(lParam));
        return 0;
    case WM_SIZE:
        Relayout(*context);
        return 0;
    case WM_DPICHANGED: {
        const UINT newDpi = HIWORD(wParam);
        const RECT* suggested = reinterpret_cast<const RECT*>(lParam);
        HandleDpiChanged(*context, newDpi, suggested);
        return 0;
    }
    case WM_SETTINGCHANGE: {
        const bool wasHighContrast = context->highContrast;
        RebuildBrushes(*context);
        if (wasHighContrast != context->highContrast) {
            RedrawWindow(hwnd, nullptr, nullptr,
                         RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
        }
        return 0;
    }
    case WM_CLOSE:
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        context->done = true;
        return 0;
    default:
        break;
    }
    return DefWindowProcW(hwnd, message, wParam, lParam);
}

void RegisterDialogClass(HINSTANCE instance) {
    static bool dialogRegistered = false;
    static bool pageRegistered = false;
    if (!dialogRegistered) {
        WNDCLASSEXW dialogClass{};
        dialogClass.cbSize = sizeof(dialogClass);
        dialogClass.lpfnWndProc = &SettingsWndProc;
        dialogClass.hInstance = instance;
        dialogClass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
        dialogClass.hbrBackground = nullptr;
        dialogClass.lpszClassName = kDialogClass;
        RegisterClassExW(&dialogClass);
        dialogRegistered = true;
    }
    if (!pageRegistered) {
        WNDCLASSEXW pageClass{};
        pageClass.cbSize = sizeof(pageClass);
        pageClass.lpfnWndProc = &PageWndProc;
        pageClass.hInstance = instance;
        pageClass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
        pageClass.hbrBackground = nullptr;
        pageClass.lpszClassName = kPageClass;
        RegisterClassExW(&pageClass);
        pageRegistered = true;
    }
}

} // namespace

bool SettingsDialog::Show(HWND owner, HINSTANCE instance, Settings& settings, UINT parentDpi) {
    RegisterDialogClass(instance);

    DialogContext context;
    context.instance = instance;
    context.owner = owner;
    context.working = settings;
    context.dpi = parentDpi != 0 ? parentDpi
                                 : QueryDialogDpi(owner != nullptr ? owner : GetDesktopWindow());
    if (context.dpi == 0) {
        context.dpi = 96;
    }
    RebuildBrushes(context);
    CreateFonts(context);

    RECT work{};
    GetWorkAreaPx(owner, work);
    const int workWidthDip = Dip(context, static_cast<int>(work.right - work.left));
    const int workHeightDip = Dip(context, static_cast<int>(work.bottom - work.top));
    int clientWidthDip = 760;
    int clientHeightDip = 560;
    ComputeInitialClientDip(workWidthDip, workHeightDip, clientWidthDip, clientHeightDip);

    RECT window{ 0, 0, Px(context, clientWidthDip), Px(context, clientHeightDip) };
    const DWORD style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN;
    const DWORD exStyle = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    AdjustWindowRectEx(&window, style, FALSE, exStyle);
    int width = window.right - window.left;
    int height = window.bottom - window.top;
    int left = static_cast<int>(work.left) + ((work.right - work.left) - width) / 2;
    int top = static_cast<int>(work.top) + ((work.bottom - work.top) - height) / 2;
    left = std::clamp(left, static_cast<int>(work.left),
                      std::max(static_cast<int>(work.left),
                               static_cast<int>(work.right) - width));
    top = std::clamp(top, static_cast<int>(work.top),
                     std::max(static_cast<int>(work.top),
                              static_cast<int>(work.bottom) - height));

    HWND hwnd = CreateWindowExW(exStyle, kDialogClass, L"SuperCopy Settings", style, left, top,
                                width, height, owner, nullptr, instance, &context);
    if (hwnd == nullptr) {
        DeleteFonts(context);
        DeleteBrushes(context);
        return false;
    }
    context.hwnd = hwnd;
    HICON icon = LoadIconW(instance, MAKEINTRESOURCEW(1));
    if (icon != nullptr) {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG, reinterpret_cast<LPARAM>(icon));
    }

    // Navigation list (native listbox, owner-drawn with token colors).
    context.nav = CreateChild(context, hwnd, L"LISTBOX", L"",
                              WS_TABSTOP | WS_VSCROLL | LBS_NOTIFY | LBS_OWNERDRAWFIXED |
                                  LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT,
                              0, 0, 200, 200, kIdNav, context.strongFont);
    if (context.nav != nullptr) {
        for (int page = 0; page < kPageCount; ++page) {
            SendMessageW(context.nav, LB_ADDSTRING, 0,
                         reinterpret_cast<LPARAM>(kPageTitles[page]));
        }
        SendMessageW(context.nav, LB_SETCURSEL, 0, 0);
        SendMessageW(context.nav, LB_SETITEMHEIGHT, 0, Px(context, kNavItemHeightDip));
        SetWindowSubclass(context.nav, &NavSubclassProc, kNavSubclassId,
                          reinterpret_cast<DWORD_PTR>(&context));
    }

    // Scrollable page host.
    context.page = CreateWindowExW(
        WS_EX_CONTROLPARENT, kPageClass, L"",
        WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_VSCROLL, 0, 0, 100, 100, hwnd, nullptr,
        instance, &context);

    // Tooltip (contract 3.11: tooltip supplies the full text for clipped labels/paths).
    context.tooltip = CreateWindowExW(
        WS_EX_TOPMOST, TOOLTIPS_CLASSW, nullptr,
        WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT,
        CW_USEDEFAULT, hwnd, nullptr, instance, nullptr);
    if (context.tooltip != nullptr) {
        SendMessageW(context.tooltip, TTM_SETMAXTIPWIDTH, 0, Px(context, 480));
    }

    BuildPageControls(context);

    // Footer buttons (dialog children, pinned; Save is the only default push button).
    context.restoreButton = CreateChild(context, hwnd, L"BUTTON", L"Restore defaults",
                                        BS_PUSHBUTTON | WS_TABSTOP, 0, 0, 128, 32, kIdRestore,
                                        context.bodyFont);
    context.saveButton = CreateChild(context, hwnd, L"BUTTON", L"Save",
                                     BS_DEFPUSHBUTTON | WS_TABSTOP, 0, 0, 96, 32, IDOK,
                                     context.bodyFont);
    context.cancelButton = CreateChild(context, hwnd, L"BUTTON", L"Cancel",
                                       BS_PUSHBUTTON | WS_TABSTOP, 0, 0, 96, 32, IDCANCEL,
                                       context.bodyFont);
    context.errorLabel = CreateChild(context, hwnd, L"STATIC", L"",
                                     SS_LEFT | SS_ENDELLIPSIS | SS_CENTERIMAGE, 0, 0, 100, 32,
                                     0, context.captionFont);
    if (context.errorLabel != nullptr) {
        ShowWindow(context.errorLabel, SW_HIDE);
    }

    ApplyToControls(context, context.working);
    Relayout(context);
    ShowWindow(hwnd, SW_SHOW);
    UpdateWindow(hwnd);
    if (context.nav != nullptr) {
        SetFocus(context.nav);
    }
    if (owner != nullptr) {
        EnableWindow(owner, FALSE);
    }

    MSG message{};
    while (!context.done) {
        const BOOL result = GetMessageW(&message, nullptr, 0, 0);
        if (result <= 0) {
            if (result == 0) {
                PostQuitMessage(static_cast<int>(message.wParam));
            }
            break;
        }
        // Explicit Enter/Escape ahead of IsDialogMessage so the custom window class behaves like
        // a real dialog (PH2-5).
        if (message.message == WM_KEYDOWN && message.wParam == VK_RETURN) {
            if (!ActivateFocusedPushButton(hwnd)) {
                HandleCommand(context, IDOK);
            }
            continue;
        }
        if (message.message == WM_KEYDOWN && message.wParam == VK_ESCAPE) {
            HandleCommand(context, IDCANCEL);
            continue;
        }
        if (IsDialogMessageW(hwnd, &message) == FALSE) {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    if (context.nav != nullptr) {
        RemoveWindowSubclass(context.nav, &NavSubclassProc, kNavSubclassId);
    }
    if (context.tooltip != nullptr) {
        DestroyWindow(context.tooltip);
        context.tooltip = nullptr;
    }
    if (!context.done && IsWindow(hwnd)) {
        DestroyWindow(hwnd);
    }
    if (owner != nullptr) {
        EnableWindow(owner, TRUE);
        SetForegroundWindow(owner);
    }
    DeleteFonts(context);
    DeleteBrushes(context);
    if (!context.accepted) {
        return false;
    }
    settings = context.result;
    return true;
}

} // namespace ui
} // namespace supercopy
