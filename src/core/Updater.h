#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <winhttp.h>

#include <atomic>
#include <string>

namespace supercopy {

// Cooperative cancellation for background update work (PH2B-1). The owner may set stop and/or
// close the published HINTERNET from another thread; the HTTP loop checks stop and enforces a
// total deadline, so a slow-drip server can never hold the caller for hours.
struct UpdaterCancel {
    std::atomic<bool> stop{ false };
    std::atomic<HINTERNET> request{ nullptr };
};

struct UpdateInfo {
    bool checked = false;      // a complete check was performed
    bool available = false;    // latest version is newer than the running one
    std::wstring latestVersion;
    std::wstring releaseUrl;
    std::wstring assetName;
    std::wstring assetUrl;
};

// Update checker/downloader (DESIGN section 13). All functions are UI-free and may run on a
// background thread; network failures are reported through error and are safe to ignore.
class Updater {
public:
    // Keep in sync with the CMake project version.
    static constexpr wchar_t kCurrentVersion[] = L"1.0.0";

    static std::wstring GetCurrentVersion();
    static std::wstring VersionFromTag(const std::wstring& tag);

    // GitHub Releases "latest" JSON -> tag and preferred Windows x64 asset.
    static bool ParseLatestReleaseJson(const std::string& json, std::wstring& tag,
                                       std::wstring& assetName, std::wstring& assetUrl);

    // Semantic-version comparison (numeric core + prerelease ordering).
    static bool IsNewerVersion(const std::wstring& latest, const std::wstring& current);

    // BCrypt CNG SHA-256 of a file compared with a hex digest (case-insensitive).
    static bool VerifySha256(const std::wstring& filePath, const std::wstring& expectedHex);

    // HTTPS GET of the GitHub "latest" API (5 s timeouts). On success fills out and returns true
    // even when no update is available; network/parse errors return false with error set.
    static bool CheckForUpdate(const std::wstring& feedUrl, const std::wstring& currentVersion,
                               UpdateInfo& out, std::wstring& error,
                               UpdaterCancel* cancel = nullptr);

    // Downloads an asset over HTTPS with short timeouts (used after a successful check).
    static bool DownloadFile(const std::wstring& url, const std::wstring& destPath,
                             std::wstring& error, UpdaterCancel* cancel = nullptr);
};

} // namespace supercopy
