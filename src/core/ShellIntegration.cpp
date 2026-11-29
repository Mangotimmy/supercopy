#include "ShellIntegration.h"

#include "Common.h"
#include "PathUtils.h"

#include <shlobj.h>
#include <shobjidl.h>

#include <vector>

namespace supercopy {
namespace {

const wchar_t* const kTargetKeys[] = { L"*", L"Directory", L"Directory\\Background", L"Drive" };
const wchar_t* const kTargetPlaceholders[] = { L"%1", L"%1", L"%V", L"%1" };
constexpr int kTargetCount = 4;

std::wstring GetExecutablePath() {
    wchar_t buffer[MAX_PATH * 4] = { 0 };
    const DWORD length = GetModuleFileNameW(nullptr, buffer, static_cast<DWORD>(std::size(buffer)));
    if (length == 0 || length >= std::size(buffer)) {
        return std::wstring();
    }
    return std::wstring(buffer, length);
}

bool WriteRegistryString(HKEY root, const std::wstring& subKey, const wchar_t* valueName,
                         const std::wstring& value, std::wstring* error) {
    HKEY key = nullptr;
    LSTATUS status = RegCreateKeyExW(root, subKey.c_str(), 0, nullptr, 0, KEY_WRITE, nullptr, &key,
                                     nullptr);
    if (status != ERROR_SUCCESS) {
        if (error != nullptr) {
            *error = L"shell: cannot create '" + subKey + L"': " + FormatErrorMessage(status);
        }
        return false;
    }
    status = RegSetValueExW(key, valueName, 0, REG_SZ,
                            reinterpret_cast<const BYTE*>(value.c_str()),
                            static_cast<DWORD>((value.size() + 1) * sizeof(wchar_t)));
    RegCloseKey(key);
    if (status != ERROR_SUCCESS) {
        if (error != nullptr) {
            *error = L"shell: cannot write '" + subKey + L"': " + FormatErrorMessage(status);
        }
        return false;
    }
    return true;
}

bool DeleteRegistryTree(const std::wstring& subKey) {
    const LSTATUS status = RegDeleteTreeW(HKEY_CURRENT_USER, subKey.c_str());
    return status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND;
}

void NotifyShellAssociationChanged() {
    // Explorer caches context menus; refresh immediately without requiring a restart (PH2B-8).
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, nullptr, nullptr);
}

void TryRemoveEmptyKey(const std::wstring& subKey) {
    HKEY key = nullptr;
    if (RegOpenKeyExW(HKEY_CURRENT_USER, subKey.c_str(), 0, KEY_READ, &key) != ERROR_SUCCESS) {
        return;
    }
    DWORD subKeys = 0;
    DWORD values = 0;
    const LSTATUS status = RegQueryInfoKeyW(key, nullptr, nullptr, nullptr, &subKeys, nullptr,
                                            nullptr, &values, nullptr, nullptr, nullptr, nullptr);
    RegCloseKey(key);
    if (status == ERROR_SUCCESS && subKeys == 0 && values == 0) {
        RegDeleteKeyW(HKEY_CURRENT_USER, subKey.c_str());
    }
}

bool CreateSendToShortcut(const std::wstring& exePath, std::wstring* error) {
    const std::wstring sendToDirectory = ShellIntegration::GetSendToDirectory();
    if (sendToDirectory.empty() || !PathUtils::EnsureDirectoryExists(sendToDirectory)) {
        if (error != nullptr) {
            *error = L"shell: cannot create the SendTo folder.";
        }
        return false;
    }

    ComPtr<IShellLinkW> link;
    HRESULT hr = CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER,
                                  IID_IShellLinkW,
                                  reinterpret_cast<void**>(link.GetAddressOf()));
    if (FAILED(hr) || !link) {
        if (error != nullptr) {
            *error = L"shell: cannot create the SendTo shortcut (COM 0x" +
                     std::to_wstring(static_cast<unsigned long>(hr)) + L").";
        }
        return false;
    }
    link->SetPath(exePath.c_str());
    link->SetArguments(L"--sources");
    const std::wstring exeDirectory = PathUtils::GetParentDirectory(exePath);
    if (!exeDirectory.empty()) {
        link->SetWorkingDirectory(exeDirectory.c_str());
    }
    link->SetDescription(L"SuperCopy");
    link->SetIconLocation(exePath.c_str(), 0);

    ComPtr<IPersistFile> persist;
    hr = link->QueryInterface(IID_IPersistFile, reinterpret_cast<void**>(persist.GetAddressOf()));
    if (FAILED(hr) || !persist) {
        if (error != nullptr) {
            *error = L"shell: cannot persist the SendTo shortcut (COM 0x" +
                     std::to_wstring(static_cast<unsigned long>(hr)) + L").";
        }
        return false;
    }
    hr = persist->Save(ShellIntegration::GetSendToShortcutPath().c_str(), TRUE);
    if (FAILED(hr)) {
        if (error != nullptr) {
            *error = L"shell: cannot save the SendTo shortcut (COM 0x" +
                     std::to_wstring(static_cast<unsigned long>(hr)) + L").";
        }
        return false;
    }
    return true;
}

} // namespace

int ShellIntegration::TargetCount() {
    return kTargetCount;
}

std::wstring ShellIntegration::PlaceholderForTarget(int targetIndex) {
    if (targetIndex < 0 || targetIndex >= kTargetCount) {
        return L"%1";
    }
    return kTargetPlaceholders[targetIndex];
}

std::wstring ShellIntegration::BuildVerbKeyPath(bool move, int targetIndex) {
    if (targetIndex < 0 || targetIndex >= kTargetCount) {
        return std::wstring();
    }
    return std::wstring(kTargetKeys[targetIndex]) + L"\\shell\\" +
           (move ? L"SuperMove" : L"SuperCopy");
}

std::wstring ShellIntegration::BuildVerbCommandLine(const std::wstring& exePath, bool move,
                                                    const wchar_t* placeholder) {
    std::wstring command = L"\"" + exePath + L"\" ";
    command += move ? L"--move --sources \"" : L"--sources \"";
    command += placeholder != nullptr ? placeholder : L"%1";
    command += L"\"";
    return command;
}

std::vector<ShellVerb> ShellIntegration::BuildVerbs(const std::wstring& exePath) {
    std::vector<ShellVerb> verbs;
    for (int target = 0; target < kTargetCount; ++target) {
        const std::wstring placeholder = PlaceholderForTarget(target);
        ShellVerb copyVerb;
        copyVerb.keyPath = BuildVerbKeyPath(false, target);
        copyVerb.displayName = L"SuperCopy to...";
        copyVerb.commandLine =
            BuildVerbCommandLine(exePath, false, placeholder.c_str());
        verbs.push_back(copyVerb);

        ShellVerb moveVerb;
        moveVerb.keyPath = BuildVerbKeyPath(true, target);
        moveVerb.displayName = L"SuperMove to...";
        moveVerb.commandLine = BuildVerbCommandLine(exePath, true, placeholder.c_str());
        verbs.push_back(moveVerb);
    }
    return verbs;
}

std::wstring ShellIntegration::GetRegistryRoot() {
    return L"Software\\Classes";
}

std::wstring ShellIntegration::GetCommandKeyPath(bool move, int targetIndex) {
    const std::wstring verbKey = BuildVerbKeyPath(move, targetIndex);
    if (verbKey.empty()) {
        return std::wstring();
    }
    return verbKey + L"\\command";
}

std::wstring ShellIntegration::GetSendToDirectory() {
    wchar_t appData[MAX_PATH * 4] = { 0 };
    const DWORD length = GetEnvironmentVariableW(L"APPDATA", appData,
                                                 static_cast<DWORD>(std::size(appData)));
    if (length == 0 || length >= std::size(appData)) {
        return std::wstring();
    }
    return PathUtils::CombinePath(
        PathUtils::CombinePath(std::wstring(appData, length), L"Microsoft\\Windows"),
        L"SendTo");
}

std::wstring ShellIntegration::GetSendToShortcutPath() {
    const std::wstring directory = GetSendToDirectory();
    if (directory.empty()) {
        return std::wstring();
    }
    return PathUtils::CombinePath(directory, L"SuperCopy.lnk");
}

std::wstring ShellIntegration::BuildSendToArguments() {
    return L"--sources";
}

bool ShellIntegration::Install(std::wstring* error) {
    if (error != nullptr) {
        error->clear();
    }
    const std::wstring exePath = GetExecutablePath();
    if (exePath.empty()) {
        if (error != nullptr) {
            *error = L"shell: cannot determine the executable path.";
        }
        return false;
    }

    const std::vector<ShellVerb> verbs = BuildVerbs(exePath);
    const auto rollback = []() {
        for (int target = 0; target < kTargetCount; ++target) {
            DeleteRegistryTree(ShellIntegration::GetRegistryRoot() + L"\\" +
                               ShellIntegration::BuildVerbKeyPath(false, target));
            DeleteRegistryTree(ShellIntegration::GetRegistryRoot() + L"\\" +
                               ShellIntegration::BuildVerbKeyPath(true, target));
        }
        const std::wstring shortcut = ShellIntegration::GetSendToShortcutPath();
        if (!shortcut.empty()) {
            DeleteFileW(PathUtils::ToExtendedPath(shortcut).c_str());
        }
        NotifyShellAssociationChanged();
    };

    for (const ShellVerb& verb : verbs) {
        const HKEY root = HKEY_CURRENT_USER;
        const std::wstring verbKey = GetRegistryRoot() + L"\\" + verb.keyPath;
        if (!WriteRegistryString(root, verbKey, nullptr, verb.displayName, error) ||
            !WriteRegistryString(root, verbKey, L"Icon", exePath, error) ||
            !WriteRegistryString(root, verbKey, L"MultiSelectModel", L"Player", error)) {
            rollback();
            return false;
        }
        const std::wstring commandKey = verbKey + L"\\command";
        if (!WriteRegistryString(root, commandKey, nullptr, verb.commandLine, error)) {
            rollback();
            return false;
        }
    }

    if (!CreateSendToShortcut(exePath, error)) {
        rollback();
        return false;
    }
    NotifyShellAssociationChanged();
    return true;
}

bool ShellIntegration::Uninstall(std::wstring* error) {
    if (error != nullptr) {
        error->clear();
    }
    bool ok = true;
    for (int target = 0; target < kTargetCount; ++target) {
        const std::wstring copyKey =
            GetRegistryRoot() + L"\\" + BuildVerbKeyPath(false, target);
        const std::wstring moveKey =
            GetRegistryRoot() + L"\\" + BuildVerbKeyPath(true, target);
        if (!DeleteRegistryTree(copyKey) || !DeleteRegistryTree(moveKey)) {
            ok = false;
        }
    }
    const std::wstring shortcut = GetSendToShortcutPath();
    if (!shortcut.empty() && PathUtils::FileExists(shortcut)) {
        if (DeleteFileW(PathUtils::ToExtendedPath(shortcut).c_str()) == FALSE) {
            ok = false;
            if (error != nullptr) {
                *error = L"shell: cannot remove the SendTo shortcut: " + GetLastErrorString();
            }
        }
    }
    // Remove the shell parents only when our verbs left them completely empty.
    for (int target = 0; target < kTargetCount; ++target) {
        const std::wstring copyParent =
            GetRegistryRoot() + L"\\" + std::wstring(kTargetKeys[target]) + L"\\shell";
        TryRemoveEmptyKey(copyParent);
    }
    NotifyShellAssociationChanged();
    if (!ok && (error == nullptr || error->empty())) {
        if (error != nullptr) {
            *error = L"shell: some Explorer entries could not be removed.";
        }
    }
    return ok;
}

bool ShellIntegration::IsInstalled() {
    const std::wstring key = GetRegistryRoot() + L"\\" + BuildVerbKeyPath(false, 0);
    HKEY handle = nullptr;
    const LSTATUS status = RegOpenKeyExW(HKEY_CURRENT_USER, key.c_str(), 0, KEY_READ, &handle);
    if (status != ERROR_SUCCESS) {
        return false;
    }
    RegCloseKey(handle);
    const std::wstring shortcut = GetSendToShortcutPath();
    return !shortcut.empty() && PathUtils::FileExists(shortcut);
}

} // namespace supercopy
