#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <commctrl.h>
#include <objbase.h>
#include <shellapi.h>

#include <cwchar>
#include <string>
#include <vector>

#include "core/ShellIntegration.h"
#include "ui/MainWindow.h"

namespace {

struct CommandLineOptions {
    bool selfTest = false;
    bool injectRenderFailure = false; // hidden: proves the self-test detects render errors
    bool openSettings = false;        // hidden: opens the settings window for verification
    bool move = false;                // --move: transfer kind for --sources
    bool installShell = false;        // hidden verification entry points
    bool uninstallShell = false;
    std::wstring copySource;
    std::wstring copyDestination;
    std::vector<std::wstring> sources; // --sources <path>...
};

CommandLineOptions ParseCommandLine() {
    CommandLineOptions options;
    int argumentCount = 0;
    LPWSTR* arguments = CommandLineToArgvW(GetCommandLineW(), &argumentCount);
    if (arguments == nullptr) {
        return options;
    }
    for (int index = 1; index < argumentCount; ++index) {
        const std::wstring argument = arguments[index];
        if (argument == L"--selftest") {
            options.selfTest = true;
        } else if (argument == L"--fail-render") {
            // Hidden developer flag used only with --selftest to verify the harness itself.
            options.injectRenderFailure = true;
        } else if (argument == L"--settings-dialog") {
            // Hidden verification flag: open the modal settings window after startup.
            options.openSettings = true;
        } else if (argument == L"--copy-src" && index + 1 < argumentCount) {
            options.copySource = arguments[++index];
        } else if (argument == L"--copy-dst" && index + 1 < argumentCount) {
            options.copyDestination = arguments[++index];
        } else if (argument == L"--sources") {
            // Consume every following path until the next option (Explorer passes file paths).
            while (index + 1 < argumentCount) {
                const std::wstring next = arguments[index + 1];
                if (next.size() >= 2 && next[0] == L'-' && next[1] == L'-') {
                    break;
                }
                options.sources.push_back(next);
                ++index;
            }
        } else if (argument == L"--move") {
            options.move = true;
        } else if (argument == L"--install-shell") {
            options.installShell = true;
        } else if (argument == L"--uninstall-shell") {
            options.uninstallShell = true;
        }
    }
    LocalFree(arguments);
    return options;
}

} // namespace

int APIENTRY wWinMain(HINSTANCE instance, HINSTANCE /*previousInstance*/, LPWSTR /*commandLine*/,
                      int showCommand) {
    const CommandLineOptions options = ParseCommandLine();

    // Common Controls v6 (activated by the manifest) provides TaskDialog and themed controls.
    INITCOMMONCONTROLSEX commonControls{};
    commonControls.dwSize = sizeof(INITCOMMONCONTROLSEX);
    commonControls.dwICC = ICC_STANDARD_CLASSES;
    (void)InitCommonControlsEx(&commonControls);

    // COM is needed for IFileOpenDialog (Add Files / Add Folder / Browse) and ShellLink.
    const HRESULT comResult =
        CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);

    // Hidden maintenance entry points used by verification (and usable manually).
    if (options.installShell || options.uninstallShell) {
        std::wstring shellError;
        const bool installed = options.installShell
                                   ? supercopy::ShellIntegration::Install(&shellError)
                                   : supercopy::ShellIntegration::Uninstall(&shellError);
        if (SUCCEEDED(comResult)) {
            CoUninitialize();
        }
        return installed ? 0 : 1;
    }

    supercopy::ui::MainWindow window;
    const int effectiveShowCommand = options.selfTest ? SW_SHOWNORMAL : showCommand;
    if (!window.Create(instance, effectiveShowCommand)) {
        window.Shutdown();
        if (SUCCEEDED(comResult)) {
            CoUninitialize();
        }
        return 1;
    }

    if (!options.sources.empty()) {
        window.PreloadFromCommandLine(options.sources, options.move);
    }
    if (options.openSettings && !options.selfTest) {
        PostMessageW(window.Hwnd(), WM_APP + 21, 0, 0);
    }

    int exitCode = 1;
    if (options.selfTest) {
        if (options.injectRenderFailure) {
            window.SetSelfTestRenderFailure(true);
        }
        exitCode = window.RunSelfTest(options.copySource, options.copyDestination) ? 0 : 1;
    } else {
        exitCode = window.RunMessageLoop();
    }

    window.Shutdown();
    // N5: fold any shutdown/renderer/UI failure into the process exit code even if the
    // message loop itself returned 0.
    if (exitCode == 0 && window.ShutdownFailure()) {
        exitCode = 1;
    }
    if (SUCCEEDED(comResult)) {
        CoUninitialize();
    }
    return exitCode;
}
