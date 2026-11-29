#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>

#include <string>
#include <vector>

namespace supercopy {

// One Explorer context-menu verb (HKCU\Software\Classes\<keyPath>, default display name,
// <keyPath>\command default command line).
struct ShellVerb {
    std::wstring keyPath;       // e.g. "*\shell\SuperCopy"
    std::wstring displayName;   // e.g. "SuperCopy to..."
    std::wstring commandLine;   // full "\"<exe>\" --sources \"%1\""
};

// Explorer integration (DESIGN section 10): context-menu verbs for files, directories,
// directory backgrounds and drives, plus a SendTo shortcut. HKCU only, no admin rights.
class ShellIntegration {
public:
    static int TargetCount();
    static std::wstring PlaceholderForTarget(int targetIndex);
    static std::wstring BuildVerbKeyPath(bool move, int targetIndex);
    static std::wstring BuildVerbCommandLine(const std::wstring& exePath, bool move,
                                             const wchar_t* placeholder);
    static std::vector<ShellVerb> BuildVerbs(const std::wstring& exePath);

    static std::wstring GetRegistryRoot();  // "Software\\Classes" (HKCU)
    static std::wstring GetCommandKeyPath(bool move, int targetIndex);

    static std::wstring GetSendToDirectory();
    static std::wstring GetSendToShortcutPath();
    static std::wstring BuildSendToArguments();

    static bool Install(std::wstring* error = nullptr);
    static bool Uninstall(std::wstring* error = nullptr);
    static bool IsInstalled();
};

} // namespace supercopy
