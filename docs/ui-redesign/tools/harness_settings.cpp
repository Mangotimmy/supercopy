#include <windows.h>
#include <commctrl.h>

#include <cmath>
#include <cstdio>
#include <string>
#include <vector>

#include "core/Settings.h"
#include "SettingsDialog.h"

// Compile the real settings dialog translation unit with its internal helpers visible so the
// layout/metrics/field-mapping contract can be asserted without UI automation.
#include "SettingsDialog.cpp"

using namespace supercopy;
using namespace supercopy::ui;

namespace {

int g_failures = 0;

void ExpectInt(const char* name, long long got, long long want) {
    if (got != want) {
        std::printf("FAIL %s: got %lld want %lld\n", name, got, want);
        ++g_failures;
    }
}

void ExpectNear(const char* name, double got, double want) {
    if (std::fabs(got - want) > 0.5) {
        std::printf("FAIL %s: got %.2f want %.2f\n", name, got, want);
        ++g_failures;
    }
}

void ExpectTrue(const char* name, bool condition) {
    if (!condition) {
        std::printf("FAIL %s\n", name);
        ++g_failures;
    }
}

struct RectExpect {
    const char* name;
    int value;
    int want;
};

void CheckMetrics(const char* prefix, const Metrics& m, bool minimum) {
    char buffer[96];
    const auto check = [&](const char* field, int got, int want) {
        _snprintf_s(buffer, _TRUNCATE, "%s.%s", prefix, field);
        ExpectInt(buffer, got, want);
    };
    if (!minimum) {
        check("navX", m.navX, 16); check("navY", m.navY, 16); check("navW", m.navW, 200);
        check("navH", m.navH, 488); check("pageX", m.pageX, 232); check("pageY", m.pageY, 16);
        check("pageW", m.pageW, 512); check("pageH", m.pageH, 488);
        check("footerY", m.footerY, 512); check("footerH", m.footerH, 32);
        check("restoreX", m.restoreX, 16); check("restoreW", m.restoreW, 128);
        check("saveX", m.saveX, 648); check("cancelX", m.cancelX, 544);
        check("errorX", m.errorX, 152); check("errorW", m.errorW, 384);
    } else {
        check("navX", m.navX, 12); check("navY", m.navY, 12); check("navW", m.navW, 180);
        check("navH", m.navH, 340); check("pageX", m.pageX, 208); check("pageY", m.pageY, 12);
        check("pageW", m.pageW, 420); check("pageH", m.pageH, 340);
        check("footerY", m.footerY, 376); check("footerH", m.footerH, 32);
        check("restoreX", m.restoreX, 12); check("restoreW", m.restoreW, 128);
        check("saveX", m.saveX, 532); check("cancelX", m.cancelX, 428);
        check("errorX", m.errorX, 148); check("errorW", m.errorW, 272);
    }
}

HWND FindControl(const DialogContext& context, int id) {
    for (const PageControl& record : context.pageControls) {
        if (GetDlgCtrlID(record.hwnd) == id) {
            return record.hwnd;
        }
    }
    return nullptr;
}

int PageOf(const DialogContext& context, int id) {
    for (const PageControl& record : context.pageControls) {
        if (GetDlgCtrlID(record.hwnd) == id) {
            return record.page;
        }
    }
    return -1;
}

double TextWidthDip(HDC dc, HFONT font, const wchar_t* text, UINT dpi) {
    HGDIOBJ previous = SelectObject(dc, font);
    SIZE size{};
    GetTextExtentPoint32W(dc, text, static_cast<int>(wcslen(text)), &size);
    SelectObject(dc, previous);
    return static_cast<double>(size.cx) * 96.0 / static_cast<double>(dpi);
}

} // namespace

int main() {
    setvbuf(stdout, nullptr, _IONBF, 0);
    INITCOMMONCONTROLSEX commonControls{};
    commonControls.dwSize = sizeof(commonControls);
    commonControls.dwICC = ICC_STANDARD_CLASSES;
    InitCommonControlsEx(&commonControls);

    // ---- Work-area clamp formulas (02 section 3.11) ----
    int width = 0;
    int height = 0;
    ComputeInitialClientDip(1440, 900, width, height);
    ExpectInt("clamp.1440.width", width, 760);
    ExpectInt("clamp.1440.height", height, 560);
    ComputeInitialClientDip(720, 450, width, height);
    ExpectInt("clamp.720.width", width, 648);
    ExpectInt("clamp.720.height", height, 420);
    ComputeInitialClientDip(600, 400, width, height);
    ExpectInt("clamp.600.width", width, 600);
    ExpectInt("clamp.600.height", height, 400);
    ComputeInitialClientDip(1920, 1200, width, height);
    ExpectInt("clamp.1920.width", width, 760);
    ExpectInt("clamp.1920.height", height, 560);

    // ---- Exact regions at 100/125/150/200% (DIP metrics are DPI independent) ----
    for (UINT dpi : { 96u, 120u, 144u, 192u }) {
        DialogContext context;
        context.dpi = dpi;
        context.owner = nullptr;
        const int pxWidth = MulDiv(760, static_cast<int>(dpi), 96);
        const int pxHeight = MulDiv(560, static_cast<int>(dpi), 96);
        Metrics metrics = ComputeMetrics(context, pxWidth, pxHeight);
        CheckMetrics("default", metrics, false);
        const int minPxWidth = MulDiv(640, static_cast<int>(dpi), 96);
        const int minPxHeight = MulDiv(420, static_cast<int>(dpi), 96);
        Metrics minimum = ComputeMetrics(context, minPxWidth, minPxHeight);
        CheckMetrics("minimum", minimum, true);
    }

    // ---- No label clipped at any DPI (14/16-DIP text within the 180-DIP label column) ----
    const wchar_t* labelTexts[] = {
        L"Workers (0 = Auto)", L"Buffer size (MiB)", L"Small-file threshold (KiB)",
        L"Default conflict policy", L"Retry count", L"Network timeout (seconds)",
        L"Update feed URL", L"Log path", L"Log verbosity"
    };
    const wchar_t* sectionTexts[] = { L"General", L"Transfer", L"Behavior", L"Integration",
                                      L"Updates", L"Advanced" };
    const wchar_t* buttonTexts[] = { L"Install Explorer menu", L"Remove Explorer menu",
                                     L"Restore defaults", L"Save", L"Cancel" };
    HDC measureDc = CreateCompatibleDC(nullptr);
    ExpectTrue("measure dc", measureDc != nullptr);
    for (UINT dpi : { 96u, 120u, 144u, 192u }) {
        HFONT body = CreateUiFont(dpi, 14, FW_NORMAL);
        HFONT section = CreateUiFont(dpi, 16, FW_SEMIBOLD);
        for (const wchar_t* text : labelTexts) {
            const double value = TextWidthDip(measureDc, body, text, dpi);
            if (value > 180.0) {
                std::printf("FAIL label '%ls' at %u dpi: %.1f DIP > 180\n", text, dpi, value);
                ++g_failures;
            }
        }
        for (const wchar_t* text : sectionTexts) {
            const double value = TextWidthDip(measureDc, section, text, dpi);
            if (value > 480.0) {
                std::printf("FAIL section '%ls' at %u dpi: %.1f DIP > 480\n", text, dpi, value);
                ++g_failures;
            }
        }
        for (const wchar_t* text : buttonTexts) {
            const double value = TextWidthDip(measureDc, body, text, dpi);
            const double limit = wcscmp(text, L"Restore defaults") == 0 ? 128.0 : 180.0;
            if (value > limit) {
                std::printf("FAIL button '%ls' at %u dpi: %.1f DIP > %.0f\n", text, dpi, value,
                            limit);
                ++g_failures;
            }
        }
        DeleteObject(body);
        DeleteObject(section);
    }
    DeleteDC(measureDc);

    // ---- Explicit 96-DPI measurement for the unavailable-100%-display case (t10/DR-1) ----
    {
        DialogContext context96;
        context96.dpi = 96;
        const Metrics m96 = ComputeMetrics(context96, 760, 560);
        const Metrics min96 = ComputeMetrics(context96, 640, 420);
        RECT outer{ 0, 0, 760, 560 };
        const DWORD style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME;
        const DWORD exStyle = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
        using AdjustWindowRectExForDpiFn = BOOL(WINAPI*)(LPRECT, DWORD, BOOL, DWORD, UINT);
        HMODULE user32 = GetModuleHandleW(L"user32.dll");
        const auto adjustForDpi = reinterpret_cast<AdjustWindowRectExForDpiFn>(
            reinterpret_cast<void*>(GetProcAddress(user32, "AdjustWindowRectExForDpi")));
        const auto adjust96 = [&](RECT& rect) {
            if (adjustForDpi != nullptr) {
                adjustForDpi(&rect, style, FALSE, exStyle, 96);
            } else {
                AdjustWindowRectEx(&rect, style, FALSE, exStyle);
            }
        };
        adjust96(outer);
        RECT minOuter{ 0, 0, 640, 420 };
        adjust96(minOuter);
        using IsThemeActiveFn = BOOL(WINAPI*)();
        using IsAppThemedFn = BOOL(WINAPI*)();
        HMODULE uxtheme = LoadLibraryW(L"uxtheme.dll");
        const auto isThemeActive = uxtheme == nullptr
                                       ? nullptr
                                       : reinterpret_cast<IsThemeActiveFn>(reinterpret_cast<void*>(
                                             GetProcAddress(uxtheme, "IsThemeActive")));
        const auto isAppThemed = uxtheme == nullptr
                                     ? nullptr
                                     : reinterpret_cast<IsAppThemedFn>(reinterpret_cast<void*>(
                                           GetProcAddress(uxtheme, "IsAppThemed")));
        using GetThreadDpiAwarenessContextFn = HANDLE(WINAPI*)();
        using AreDpiAwarenessContextsEqualFn = BOOL(WINAPI*)(HANDLE, HANDLE);
        const auto getContext = reinterpret_cast<GetThreadDpiAwarenessContextFn>(
            reinterpret_cast<void*>(GetProcAddress(user32, "GetThreadDpiAwarenessContext")));
        const auto contextsEqual = reinterpret_cast<AreDpiAwarenessContextsEqualFn>(
            reinterpret_cast<void*>(GetProcAddress(user32, "AreDpiAwarenessContextsEqual")));
        HANDLE dpiContext = getContext == nullptr ? nullptr : getContext();
        const bool pmv2 = contextsEqual != nullptr && dpiContext != nullptr &&
                          contextsEqual(dpiContext, reinterpret_cast<HANDLE>(-4)) != FALSE;
        std::printf("96dpi measurement: pmv2=%d client=760x560 outer=%dx%d nav=(%d,%d,%dx%d) "
                    "page=(%d,%d,%dx%d) footer=(%d,%d,%dx%d) minClient=640x420 minOuter=%dx%d "
                    "themeActive=%d appThemed=%d\n",
                    pmv2 ? 1 : 0, outer.right - outer.left, outer.bottom - outer.top, m96.navX,
                    m96.navY,
                    m96.navW, m96.navH, m96.pageX, m96.pageY, m96.pageW, m96.pageH, m96.pad,
                    m96.footerY, m96.widthDip - 2 * m96.pad, m96.footerH,
                    minOuter.right - minOuter.left, minOuter.bottom - minOuter.top,
                    isThemeActive != nullptr && isThemeActive() ? 1 : 0,
                    isAppThemed != nullptr && isAppThemed() ? 1 : 0);
        ExpectInt("96dpi nav width", m96.navW, 200);
        ExpectInt("96dpi page width", m96.pageW, 512);
        ExpectInt("96dpi footer x", m96.pad, 16);
        ExpectInt("96dpi min nav width", min96.navW, 180);
        if (uxtheme != nullptr) {
            FreeLibrary(uxtheme);
        }
    }

    // ---- Real controls: page mapping, defaults round-trip, validation ----
    RegisterDialogClass(GetModuleHandleW(nullptr));
    WNDCLASSEXW parentClass{};
    parentClass.cbSize = sizeof(parentClass);
    parentClass.lpfnWndProc = DefWindowProcW;
    parentClass.hInstance = GetModuleHandleW(nullptr);
    parentClass.lpszClassName = L"SettingsHarnessParent";
    RegisterClassExW(&parentClass);
    HWND parent = CreateWindowExW(0, parentClass.lpszClassName, L"", WS_OVERLAPPEDWINDOW, 0, 0,
                                  800, 600, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    ExpectTrue("parent window", parent != nullptr);

    DialogContext context;
    context.instance = GetModuleHandleW(nullptr);
    context.hwnd = parent;
    context.dpi = 96;
    RebuildBrushes(context);
    CreateFonts(context);
    context.page = CreateWindowExW(WS_EX_CONTROLPARENT, kPageClass, L"",
                                   WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_VSCROLL, 0, 0,
                                   512, 488, parent, nullptr, context.instance, &context);
    ExpectTrue("page window", context.page != nullptr);
    BuildPageControls(context);

    ExpectInt("content.general", context.pageContentBottom[kPageGeneral], 220);
    ExpectInt("content.transfer", context.pageContentBottom[kPageTransfer], 260);
    ExpectInt("content.behavior", context.pageContentBottom[kPageBehavior], 180);
    ExpectInt("content.integration", context.pageContentBottom[kPageIntegration], 126);
    ExpectInt("content.updates", context.pageContentBottom[kPageUpdates], 140);
    ExpectInt("content.advanced", context.pageContentBottom[kPageAdvanced], 220);

    ExpectInt("page.workers", PageOf(context, kIdWorkers), kPageGeneral);
    ExpectInt("page.buffer", PageOf(context, kIdBuffer), kPageGeneral);
    ExpectInt("page.smallFile", PageOf(context, kIdSmallFile), kPageGeneral);
    ExpectInt("page.policy", PageOf(context, kIdPolicy), kPageGeneral);
    ExpectInt("page.verify", PageOf(context, kIdVerify), kPageTransfer);
    ExpectInt("page.timestamps", PageOf(context, kIdTimestamps), kPageTransfer);
    ExpectInt("page.attributes", PageOf(context, kIdAttributes), kPageTransfer);
    ExpectInt("page.retry", PageOf(context, kIdRetry), kPageTransfer);
    ExpectInt("page.timeout", PageOf(context, kIdTimeout), kPageTransfer);
    ExpectInt("page.minimize", PageOf(context, kIdMinimize), kPageBehavior);
    ExpectInt("page.closeToTray", PageOf(context, kIdCloseToTray), kPageBehavior);
    ExpectInt("page.notifications", PageOf(context, kIdNotifications), kPageBehavior);
    ExpectInt("page.install", PageOf(context, kIdInstallShell), kPageIntegration);
    ExpectInt("page.remove", PageOf(context, kIdRemoveShell), kPageIntegration);
    ExpectInt("page.feed", PageOf(context, kIdFeedUrl), kPageUpdates);
    ExpectInt("page.checkUpdates", PageOf(context, kIdCheckUpdates), kPageUpdates);
    ExpectInt("page.logPath", PageOf(context, kIdLogPath), kPageAdvanced);
    ExpectInt("page.logVerbosity", PageOf(context, kIdLogVerbosity), kPageAdvanced);
    ExpectInt("page.acl", PageOf(context, kIdAcl), kPageAdvanced);
    ExpectInt("page.owner", PageOf(context, kIdOwner), kPageAdvanced);
    ExpectTrue("all ids present",
               FindControl(context, kIdWorkers) != nullptr && FindControl(context, kIdAcl) != nullptr &&
                   FindControl(context, kIdOwner) != nullptr);

    ApplyToControls(context, Settings::Defaults());
    Settings readBack;
    std::wstring error;
    ExpectTrue("defaults read works", ReadControls(context, readBack, error));
    const Settings defaults = Settings::Defaults();
    ExpectInt("defaults.workers", readBack.workers, defaults.workers);
    ExpectInt("defaults.buffer", static_cast<long long>(readBack.bufferBytes),
              static_cast<long long>(defaults.bufferBytes));
    ExpectInt("defaults.smallFile", static_cast<long long>(readBack.smallFileBytes),
              static_cast<long long>(defaults.smallFileBytes));
    ExpectInt("defaults.policy", static_cast<int>(readBack.defaultConflictPolicy),
              static_cast<int>(defaults.defaultConflictPolicy));
    ExpectInt("defaults.verify", readBack.verifyByDefault ? 1 : 0,
              defaults.verifyByDefault ? 1 : 0);
    ExpectInt("defaults.timestamps", readBack.preserveTimestamps ? 1 : 0,
              defaults.preserveTimestamps ? 1 : 0);
    ExpectInt("defaults.attributes", readBack.preserveAttributes ? 1 : 0,
              defaults.preserveAttributes ? 1 : 0);
    ExpectInt("defaults.acl", readBack.preserveAcl ? 1 : 0, defaults.preserveAcl ? 1 : 0);
    ExpectInt("defaults.owner", readBack.preserveOwner ? 1 : 0, defaults.preserveOwner ? 1 : 0);
    ExpectInt("defaults.minimize", readBack.minimizeToTray ? 1 : 0,
              defaults.minimizeToTray ? 1 : 0);
    ExpectInt("defaults.closeToTray", readBack.closeToTray ? 1 : 0,
              defaults.closeToTray ? 1 : 0);
    ExpectInt("defaults.notifications", readBack.showNotifications ? 1 : 0,
              defaults.showNotifications ? 1 : 0);
    ExpectInt("defaults.checkUpdates", readBack.checkForUpdates ? 1 : 0,
              defaults.checkForUpdates ? 1 : 0);
    ExpectInt("defaults.verbosity", readBack.logVerbosity, defaults.logVerbosity);
    ExpectInt("defaults.retry", readBack.retryCount, defaults.retryCount);
    ExpectInt("defaults.timeout", static_cast<long long>(readBack.networkTimeoutMs),
              static_cast<long long>(defaults.networkTimeoutMs));
    ExpectTrue("defaults.logPath", readBack.logPath == defaults.logPath);
    ExpectTrue("defaults.feed", readBack.updateFeedUrl == defaults.updateFeedUrl);
    ExpectTrue("sound stays disabled", !readBack.soundEnabled);

    // Non-default values round-trip through every exposed control (field mapping proof).
    Settings custom = Settings::Defaults();
    custom.workers = 4;
    custom.bufferBytes = 4ull * 1024ull * 1024ull;
    custom.smallFileBytes = 8ull * 1024ull;
    custom.defaultConflictPolicy = ConflictPolicy::Rename;
    custom.verifyByDefault = true;
    custom.preserveTimestamps = false;
    custom.preserveAttributes = false;
    custom.preserveAcl = true;
    custom.preserveOwner = true;
    custom.minimizeToTray = true;
    custom.closeToTray = true;
    custom.showNotifications = false;
    custom.retryCount = 5;
    custom.networkTimeoutMs = 45000;
    custom.retryDelayMs = 750;
    custom.verifyAlgorithm = L"SHA512";
    custom.logPath = L"C:\\temp\\a very long log path\\nested\\supercopy.log";
    custom.logVerbosity = 2;
    custom.updateFeedUrl = L"https://example.invalid/releases/latest";
    custom.checkForUpdates = true;
    custom.soundEnabled = true;
    context.working = custom; // the dialog's loaded settings preserve unexposed fields
    ApplyToControls(context, custom);
    context.policyTouched = true;
    Settings customRead;
    ExpectTrue("custom read works", ReadControls(context, customRead, error));
    ExpectInt("custom.workers", customRead.workers, 4);
    ExpectInt("custom.buffer", static_cast<long long>(customRead.bufferBytes),
              4ll * 1024ll * 1024ll);
    ExpectInt("custom.smallFile", static_cast<long long>(customRead.smallFileBytes), 8192);
    ExpectInt("custom.policy", static_cast<int>(customRead.defaultConflictPolicy),
              static_cast<int>(ConflictPolicy::Rename));
    ExpectInt("custom.verify", customRead.verifyByDefault ? 1 : 0, 1);
    ExpectInt("custom.timestamps", customRead.preserveTimestamps ? 1 : 0, 0);
    ExpectInt("custom.attributes", customRead.preserveAttributes ? 1 : 0, 0);
    ExpectInt("custom.acl", customRead.preserveAcl ? 1 : 0, 1);
    ExpectInt("custom.owner", customRead.preserveOwner ? 1 : 0, 1);
    ExpectInt("custom.minimize", customRead.minimizeToTray ? 1 : 0, 1);
    ExpectInt("custom.closeToTray", customRead.closeToTray ? 1 : 0, 1);
    ExpectInt("custom.notifications", customRead.showNotifications ? 1 : 0, 0);
    ExpectInt("custom.retry", customRead.retryCount, 5);
    ExpectInt("custom.timeout", static_cast<long long>(customRead.networkTimeoutMs), 45000);
    ExpectInt("custom.verbosity", customRead.logVerbosity, 2);
    ExpectTrue("custom.logPath", customRead.logPath == custom.logPath);
    ExpectTrue("custom.feed", customRead.updateFeedUrl == custom.updateFeedUrl);
    ExpectInt("custom.checkUpdates", customRead.checkForUpdates ? 1 : 0, 1);
    ExpectInt("unexposed retryDelay preserved", customRead.retryDelayMs, 750);
    ExpectTrue("verifyAlgorithm normalized", customRead.verifyAlgorithm == L"SHA256");
    ExpectTrue("sound forced off", !customRead.soundEnabled);
    ExpectInt("policy combo items", SendMessageW(context.policy, CB_GETCOUNT, 0, 0), 3);
    ExpectInt("verbosity combo items", SendMessageW(context.logVerbosity, CB_GETCOUNT, 0, 0), 4);
    ApplyToControls(context, Settings::Defaults());
    ExpectInt("policy combo items reset", SendMessageW(context.policy, CB_GETCOUNT, 0, 0), 3);
    ExpectInt("verbosity combo items reset",
              SendMessageW(context.logVerbosity, CB_GETCOUNT, 0, 0), 4);

    // Validation keeps the same ranges and message semantics.
    SetWindowTextW(context.workers, L"99");
    ExpectTrue("invalid workers rejected", !ReadControls(context, readBack, error));
    ExpectTrue("validation error text", error.find(L"Workers") != std::wstring::npos);
    SetWindowTextW(context.workers, L"4");
    ExpectTrue("valid workers accepted", ReadControls(context, readBack, error));
    ExpectInt("workers=4", readBack.workers, 4);
    SetWindowTextW(context.timeout, L"601");
    ExpectTrue("invalid timeout rejected", !ReadControls(context, readBack, error));
    SetWindowTextW(context.timeout, L"30");

    // Restore-defaults path (used by the Restore defaults button) resets the controls only.
    ApplyToControls(context, Settings::Defaults());
    wchar_t workersText[16]{};
    GetWindowTextW(context.workers, workersText, 16);
    ExpectTrue("restore workers text", wcscmp(workersText, L"0") == 0);

    // ---- Page scrollbar and wheel at a forced small window (contract 3.11) ----
    SetWindowPos(parent, nullptr, 0, 0, 520, 260,
                 SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    Relayout(context);
    SCROLLINFO scrollInfo{};
    scrollInfo.cbSize = sizeof(scrollInfo);
    scrollInfo.fMask = SIF_ALL;
    GetScrollInfo(context.page, SB_VERT, &scrollInfo);
    ExpectTrue("page scroll range", scrollInfo.nMax > 0);
    SendMessageW(context.page, WM_MOUSEWHEEL,
                 MAKEWPARAM(0, static_cast<WORD>(-WHEEL_DELTA)), 0);
    ExpectTrue("wheel scrolled page", context.scrollPx > 0);
    scrollInfo.fMask = SIF_POS;
    GetScrollInfo(context.page, SB_VERT, &scrollInfo);
    ExpectInt("scrollbar position", scrollInfo.nPos, context.scrollPx);
    SendMessageW(context.page, WM_VSCROLL, SB_TOP, 0);
    ExpectInt("scroll top", context.scrollPx, 0);
    SendMessageW(context.page, WM_VSCROLL, SB_LINEDOWN, 0);
    ExpectTrue("scroll line down", context.scrollPx > 0);

    // ---- WM_GETMINMAXINFO minimum (640x420 DIP where the work area allows) ----
    SetWindowLongPtrW(parent, GWL_STYLE,
                      WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME);
    MINMAXINFO info{};
    context.dpi = 96;
    HandleDialogMinMax(context, &info);
    RECT expected{ 0, 0, 640, 420 };
    AdjustWindowRectEx(&expected, static_cast<DWORD>(GetWindowLongW(parent, GWL_STYLE)), FALSE,
                       static_cast<DWORD>(GetWindowLongW(parent, GWL_EXSTYLE)));
    ExpectInt("minmax.x", info.ptMinTrackSize.x, expected.right - expected.left);
    ExpectInt("minmax.y", info.ptMinTrackSize.y, expected.bottom - expected.top);

    // ---- WM_DPICHANGED path: fonts recreate, layout remains DIP-based ----
    RECT suggested{ 0, 0, MulDiv(760, 144, 96), MulDiv(560, 144, 96) };
    AdjustWindowRectEx(&suggested, static_cast<DWORD>(GetWindowLongW(parent, GWL_STYLE)), FALSE,
                       static_cast<DWORD>(GetWindowLongW(parent, GWL_EXSTYLE)));
    HandleDpiChanged(context, 144, &suggested);
    ExpectInt("dpi after change", context.dpi, 144);
    ExpectTrue("fonts recreated", context.bodyFont != nullptr && context.sectionFont != nullptr);
    RECT dpiClient{};
    GetClientRect(parent, &dpiClient);
    const int dpiWidthDip = MulDiv(dpiClient.right, 96, 144);
    const int dpiHeightDip = MulDiv(dpiClient.bottom, 96, 144);
    ExpectTrue("dpi client width", dpiWidthDip >= 600 && dpiWidthDip <= 760);
    ExpectTrue("dpi client height", dpiHeightDip >= 380 && dpiHeightDip <= 560);
    std::printf("dpi change: client %dx%d DIP at 144 dpi\n", dpiWidthDip, dpiHeightDip);

    DestroyWindow(context.page);
    DestroyWindow(parent);
    DeleteFonts(context);
    DeleteBrushes(context);
    std::printf("font family: %ls\n", UiFontFamily());
    std::printf(g_failures == 0 ? "ALL SETTINGS CONTRACT CHECKS PASSED\n" : "FAILURES=%d\n",
                g_failures);
    return g_failures == 0 ? 0 : 1;
}
