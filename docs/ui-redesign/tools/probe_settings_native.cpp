// Per-Monitor-v2 native probe for the SuperCopy Settings dialog (t10/DR-1).
// Compiled with the product manifest (PMv2 + Common Controls v6), it launches the real app,
// measures the full window at the true monitor DPI, asserts native theming, and saves BMPs.
#include <windows.h>
#include <commctrl.h>

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <string>
#include <utility>
#include <vector>

namespace {

using GetDpiForWindowFn = UINT(WINAPI*)(HWND);
using GetThreadDpiAwarenessContextFn = HANDLE(WINAPI*)();
using GetAwarenessFromDpiAwarenessContextFn = int(WINAPI*)(HANDLE);
using AreDpiAwarenessContextsEqualFn = BOOL(WINAPI*)(HANDLE, HANDLE);
using IsThemeActiveFn = BOOL(WINAPI*)();
using IsAppThemedFn = BOOL(WINAPI*)();
using GetWindowThemeFn = HANDLE(WINAPI*)(HWND);

struct FindWindowState {
    DWORD pid = 0;
    const wchar_t* title = nullptr;
    HWND hwnd = nullptr;
};

BOOL CALLBACK FindWindowCallback(HWND hwnd, LPARAM param) {
    auto* state = reinterpret_cast<FindWindowState*>(param);
    DWORD pid = 0;
    GetWindowThreadProcessId(hwnd, &pid);
    if (pid != state->pid) {
        return TRUE;
    }
    wchar_t title[256]{};
    GetWindowTextW(hwnd, title, 256);
    if (wcscmp(title, state->title) == 0) {
        state->hwnd = hwnd;
        return FALSE;
    }
    return TRUE;
}

UINT QueryDpi(HWND hwnd) {
    HMODULE user32 = GetModuleHandleW(L"user32.dll");
    const auto getDpi = user32 == nullptr
                            ? nullptr
                            : reinterpret_cast<GetDpiForWindowFn>(reinterpret_cast<void*>(
                                  GetProcAddress(user32, "GetDpiForWindow")));
    if (getDpi != nullptr) {
        const UINT dpi = getDpi(hwnd);
        if (dpi != 0) {
            return dpi;
        }
    }
    HDC dc = GetDC(hwnd);
    const UINT dpi = dc == nullptr ? 96u : static_cast<UINT>(GetDeviceCaps(dc, LOGPIXELSY));
    if (dc != nullptr) {
        ReleaseDC(hwnd, dc);
    }
    return dpi == 0 ? 96 : dpi;
}

int Px(UINT dpi, int dip) {
    return MulDiv(dip, static_cast<int>(dpi), 96);
}

RECT ChildRect(HWND parent, int id) {
    HWND child = GetDlgItem(parent, id);
    RECT rect{};
    if (child != nullptr) {
        GetWindowRect(child, &rect);
        POINT origin{ 0, 0 };
        ClientToScreen(parent, &origin);
        OffsetRect(&rect, -origin.x, -origin.y);
    }
    return rect;
}

HWND FindChildClass(HWND parent, const wchar_t* className) {
    HWND found = nullptr;
    std::pair<const wchar_t*, HWND*> target{ className, &found };
    EnumChildWindows(
        parent,
        [](HWND hwnd, LPARAM param) -> BOOL {
            auto* pair = reinterpret_cast<std::pair<const wchar_t*, HWND*>*>(param);
            wchar_t name[128]{};
            GetClassNameW(hwnd, name, 128);
            if (wcscmp(name, pair->first) == 0) {
                *pair->second = hwnd;
                return FALSE;
            }
            return TRUE;
        },
        reinterpret_cast<LPARAM>(&target));
    return found;
}

bool SaveWindowBmp(HWND hwnd, const std::wstring& path) {
    RECT rect{};
    if (!GetWindowRect(hwnd, &rect)) {
        return false;
    }
    const int width = rect.right - rect.left;
    const int height = rect.bottom - rect.top;
    if (width <= 0 || height <= 0) {
        return false;
    }
    HDC screen = GetDC(nullptr);
    HDC mem = CreateCompatibleDC(screen);
    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    void* bits = nullptr;
    HBITMAP bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
    if (mem == nullptr || bitmap == nullptr || bits == nullptr) {
        if (bitmap != nullptr) DeleteObject(bitmap);
        if (mem != nullptr) DeleteDC(mem);
        if (screen != nullptr) ReleaseDC(nullptr, screen);
        return false;
    }
    HGDIOBJ old = SelectObject(mem, bitmap);
    const BOOL printed = PrintWindow(hwnd, mem, 0);
    bool ok = false;
    if (printed) {
        BITMAPFILEHEADER fileHeader{};
        fileHeader.bfType = 0x4D42;
        fileHeader.bfOffBits = sizeof(BITMAPFILEHEADER) + sizeof(BITMAPINFOHEADER);
        fileHeader.bfSize = fileHeader.bfOffBits + static_cast<DWORD>(width * height * 4);
        BITMAPINFOHEADER header{};
        header.biSize = sizeof(BITMAPINFOHEADER);
        header.biWidth = width;
        header.biHeight = -height;
        header.biPlanes = 1;
        header.biBitCount = 32;
        header.biCompression = BI_RGB;
        FILE* file = _wfopen(path.c_str(), L"wb");
        if (file != nullptr) {
            fwrite(&fileHeader, sizeof(fileHeader), 1, file);
            fwrite(&header, sizeof(header), 1, file);
            fwrite(bits, 1, static_cast<size_t>(width) * height * 4, file);
            fclose(file);
            ok = true;
        }
    }
    SelectObject(mem, old);
    DeleteObject(bitmap);
    DeleteDC(mem);
    ReleaseDC(nullptr, screen);
    return ok;
}

bool ResizeClient(HWND hwnd, UINT dpi, int clientWidthDip, int clientHeightDip) {
    RECT rect{ 0, 0, Px(dpi, clientWidthDip), Px(dpi, clientHeightDip) };
    const DWORD style = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_STYLE));
    const DWORD exStyle = static_cast<DWORD>(GetWindowLongW(hwnd, GWL_EXSTYLE));
    AdjustWindowRectEx(&rect, style, GetMenu(hwnd) != nullptr, exStyle);
    return SetWindowPos(hwnd, nullptr, 0, 0, rect.right - rect.left, rect.bottom - rect.top,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) != FALSE;
}

std::wstring TempDirectory() {
    wchar_t temp[MAX_PATH]{};
    const DWORD length = GetEnvironmentVariableW(L"TEMP", temp, MAX_PATH);
    std::wstring dir = length > 0 && length < MAX_PATH ? temp : L".";
    dir += L"\\scui_settings_pmv2";
    CreateDirectoryW(dir.c_str(), nullptr);
    return dir;
}

void PrintLayout(const char* label, HWND hwnd, UINT dpi) {
    RECT outer{};
    RECT client{};
    GetWindowRect(hwnd, &outer);
    GetClientRect(hwnd, &client);
    const float scale = static_cast<float>(dpi) / 96.0f;
    const RECT nav = ChildRect(hwnd, 1200);
    const RECT restore = ChildRect(hwnd, 1021);
    const RECT save = ChildRect(hwnd, 1);
    const RECT cancel = ChildRect(hwnd, 2);
    std::printf("%s: dpi=%u client_px=%dx%d client_dip=%.1fx%.1f outer_px=%dx%d "
                "outer_dip=%.1fx%.1f\n",
                label, dpi, client.right - client.left, client.bottom - client.top,
                (client.right - client.left) / scale, (client.bottom - client.top) / scale,
                outer.right - outer.left, outer.bottom - outer.top,
                (outer.right - outer.left) / scale, (outer.bottom - outer.top) / scale);
    std::printf("  nav px=%ld,%ld %ldx%ld save=%ld,%ld %ldx%ld cancel=%ld,%ld %ldx%ld "
                "restore=%ld,%ld %ldx%ld\n",
                nav.left, nav.top, nav.right - nav.left, nav.bottom - nav.top, save.left,
                save.top, save.right - save.left, save.bottom - save.top, cancel.left,
                cancel.top, cancel.right - cancel.left, cancel.bottom - cancel.top,
                restore.left, restore.top, restore.right - restore.left,
                restore.bottom - restore.top);
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    HMODULE user32 = GetModuleHandleW(L"user32.dll");
    // The embedded manifest already selects PMv2; this call is a no-op fallback when the
    // manifest is stripped. Resolve it dynamically because the project targets Win7 headers.
    const HANDLE pmv2Context = reinterpret_cast<HANDLE>(-4);
    using SetProcessDpiAwarenessContextFn = BOOL(WINAPI*)(HANDLE);
    const auto setContext = reinterpret_cast<SetProcessDpiAwarenessContextFn>(
        reinterpret_cast<void*>(GetProcAddress(user32, "SetProcessDpiAwarenessContext")));
    if (setContext != nullptr) {
        (void)setContext(pmv2Context);
    }
    const auto getContext = reinterpret_cast<GetThreadDpiAwarenessContextFn>(
        reinterpret_cast<void*>(GetProcAddress(user32, "GetThreadDpiAwarenessContext")));
    const auto awarenessOf = reinterpret_cast<GetAwarenessFromDpiAwarenessContextFn>(
        reinterpret_cast<void*>(GetProcAddress(user32,
                                              "GetAwarenessFromDpiAwarenessContext")));
    const auto contextsEqual = reinterpret_cast<AreDpiAwarenessContextsEqualFn>(
        reinterpret_cast<void*>(GetProcAddress(user32, "AreDpiAwarenessContextsEqual")));
    HANDLE context = getContext == nullptr ? nullptr : getContext();
    const bool pmv2 = contextsEqual != nullptr && context != nullptr &&
                      contextsEqual(context, pmv2Context) != FALSE;
    const int awareness = awarenessOf == nullptr || context == nullptr
                              ? -1
                              : awarenessOf(context);
    std::printf("probe awareness=%d per_monitor_v2=%d\n", awareness, pmv2 ? 1 : 0);

    HMODULE uxtheme = LoadLibraryW(L"uxtheme.dll");
    const auto isThemeActive = uxtheme == nullptr
                                   ? nullptr
                                   : reinterpret_cast<IsThemeActiveFn>(reinterpret_cast<void*>(
                                         GetProcAddress(uxtheme, "IsThemeActive")));
    const auto isAppThemed = uxtheme == nullptr
                                 ? nullptr
                                 : reinterpret_cast<IsAppThemedFn>(reinterpret_cast<void*>(
                                       GetProcAddress(uxtheme, "IsAppThemed")));
    const auto getWindowTheme = uxtheme == nullptr
                                    ? nullptr
                                    : reinterpret_cast<GetWindowThemeFn>(reinterpret_cast<void*>(
                                          GetProcAddress(uxtheme, "GetWindowTheme")));

    std::wstring executable = L"build\\Release\\SuperCopy.exe";
    if (argc > 1) {
        executable = argv[1];
    }
    const std::wstring outDir = argc > 2 ? argv[2] : TempDirectory();
    CreateDirectoryW(outDir.c_str(), nullptr);

    std::wstring command = L"\"" + executable + L"\" --settings-dialog";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    std::vector<wchar_t> mutableCommand(command.begin(), command.end());
    mutableCommand.push_back(L'\0');
    if (!CreateProcessW(nullptr, mutableCommand.data(), nullptr, nullptr, FALSE, 0, nullptr,
                        nullptr, &startup, &process)) {
        std::printf("FAIL CreateProcess error=%lu\n", GetLastError());
        return 1;
    }

    HWND dialog = nullptr;
    for (int attempt = 0; attempt < 200 && dialog == nullptr; ++attempt) {
        Sleep(100);
        FindWindowState state{ process.dwProcessId, L"SuperCopy Settings", nullptr };
        EnumWindows(&FindWindowCallback, reinterpret_cast<LPARAM>(&state));
        dialog = state.hwnd;
    }
    if (dialog == nullptr) {
        std::printf("FAIL settings dialog not found\n");
        TerminateProcess(process.hProcess, 1);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        return 1;
    }
    Sleep(700);

    const UINT dpi = QueryDpi(dialog);
    HWND save = GetDlgItem(dialog, 1);
    HWND cancel = GetDlgItem(dialog, 2);
    HWND restore = GetDlgItem(dialog, 1021);
    const bool themed = isThemeActive != nullptr && isThemeActive() != FALSE;
    const bool appThemed = isAppThemed != nullptr && isAppThemed() != FALSE;
    const bool buttonTheme = save != nullptr && getWindowTheme != nullptr &&
                             getWindowTheme(save) != nullptr;
    std::printf("dpi=%u themeActive=%d appThemed=%d saveWindowTheme=%d\n", dpi, themed ? 1 : 0,
                appThemed ? 1 : 0, buttonTheme ? 1 : 0);

    PrintLayout("default", dialog, dpi);
    bool ok = true;
    ok = SaveWindowBmp(dialog, outDir + L"\\settings_pmv2_760x560_page0.bmp") && ok;

    HWND nav = FindChildClass(dialog, L"ListBox");
    if (nav != nullptr) {
        SendMessageW(nav, LB_SETCURSEL, 5, 0);
        SendMessageW(dialog, WM_COMMAND, MAKEWPARAM(1200, LBN_SELCHANGE),
                     reinterpret_cast<LPARAM>(nav));
        Sleep(250);
    }

    ok = ResizeClient(dialog, dpi, 640, 420) && ok;
    Sleep(400);
    PrintLayout("minimum_640x420", dialog, dpi);
    ok = SaveWindowBmp(dialog, outDir + L"\\settings_min_640x420_page5.bmp") && ok;

    ok = ResizeClient(dialog, dpi, 648, 420) && ok;
    Sleep(400);
    PrintLayout("workarea_648x420", dialog, dpi);
    ok = SaveWindowBmp(dialog, outDir + L"\\settings_648x420_page5.bmp") && ok;

    ok = ResizeClient(dialog, dpi, 820, 600) && ok;
    Sleep(400);
    PrintLayout("resize_820x600", dialog, dpi);
    ok = SaveWindowBmp(dialog, outDir + L"\\settings_820x600_page5.bmp") && ok;

    RECT client{};
    GetClientRect(dialog, &client);
    const int widthDip = MulDiv(client.right, 96, static_cast<int>(dpi));
    const int heightDip = MulDiv(client.bottom, 96, static_cast<int>(dpi));
    const bool footerVisible = save != nullptr && cancel != nullptr && restore != nullptr &&
                               IsWindowVisible(save) && IsWindowVisible(cancel) &&
                               IsWindowVisible(restore);
    std::printf("final client=%dx%d DIP footerVisible=%d sysmenu=%d topLevelTheme=%d\n",
                widthDip, heightDip, footerVisible ? 1 : 0,
                GetSystemMenu(dialog, FALSE) != nullptr ? 1 : 0,
                getWindowTheme != nullptr && getWindowTheme(dialog) != nullptr ? 1 : 0);

    if (!pmv2 || dpi < 96 || !themed || !appThemed || !footerVisible || widthDip != 820 ||
        heightDip != 600 || !ok) {
        ok = false;
    }

    SendMessageW(dialog, WM_COMMAND, IDCANCEL, 0);
    WaitForSingleObject(process.hProcess, 2000);
    DWORD exitCode = 1;
    if (GetExitCodeProcess(process.hProcess, &exitCode) && exitCode == STILL_ACTIVE) {
        TerminateProcess(process.hProcess, 1);
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    if (uxtheme != nullptr) {
        FreeLibrary(uxtheme);
    }
    std::printf(ok ? "PMV2 SETTINGS EVIDENCE PASSED\n" : "PMV2 SETTINGS EVIDENCE FAILED\n");
    return ok ? 0 : 1;
}
