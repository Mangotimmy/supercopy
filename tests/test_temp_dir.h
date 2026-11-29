#pragma once

// Unique, self-cleaning temporary directory for unit tests.
//
// Every TempDir instance gets its own directory whose name embeds the process id, a
// steady-clock timestamp and a per-process counter. Tests therefore never observe files
// left behind by a previous test invocation, a previous SECTION or a previous run of the
// binary (P1-2: order-independent and rerunnable tests). The directory and everything in
// it is removed when the TempDir goes out of scope, including on an assertion failure.

#include "core/PathUtils.h"

#include <atomic>
#include <chrono>
#include <string>
#include <windows.h>

namespace supercopy_test {

inline std::wstring GetSystemTempPath() {
    wchar_t tempPath[MAX_PATH] = { 0 };
    const DWORD length = GetTempPathW(MAX_PATH, tempPath);
    if (length == 0 || length >= MAX_PATH) {
        return L".";
    }
    return std::wstring(tempPath, length);
}

inline void RemoveDirectoryRecursive(const std::wstring& dirPath) {
    const std::wstring searchPattern =
        supercopy::PathUtils::CombinePath(supercopy::PathUtils::ToExtendedPath(dirPath), L"*");
    WIN32_FIND_DATAW findData{};
    HANDLE findHandle = FindFirstFileW(searchPattern.c_str(), &findData);
    if (findHandle != INVALID_HANDLE_VALUE) {
        do {
            if (wcscmp(findData.cFileName, L".") == 0 || wcscmp(findData.cFileName, L"..") == 0) {
                continue;
            }
            const std::wstring child = supercopy::PathUtils::CombinePath(dirPath, findData.cFileName);
            const std::wstring childExt = supercopy::PathUtils::ToExtendedPath(child);
            if ((findData.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
                // Do not recurse into junctions/symlinks: that could leave the temp tree
                // and even loop forever. Removing the reparse point removes only the link.
                if ((findData.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0) {
                    RemoveDirectoryW(childExt.c_str());
                } else {
                    RemoveDirectoryRecursive(child);
                }
            } else {
                // Clear read-only/hidden so the temp tree can always be deleted.
                SetFileAttributesW(childExt.c_str(), FILE_ATTRIBUTE_NORMAL);
                DeleteFileW(childExt.c_str());
            }
        } while (FindNextFileW(findHandle, &findData));
        FindClose(findHandle);
    }
    const std::wstring dirExt = supercopy::PathUtils::ToExtendedPath(dirPath);
    SetFileAttributesW(dirExt.c_str(), FILE_ATTRIBUTE_NORMAL);
    RemoveDirectoryW(dirExt.c_str());
}

class TempDir {
public:
    explicit TempDir(const wchar_t* tag) {
        static std::atomic<unsigned int> counter{ 0 };
        const unsigned int index = counter.fetch_add(1, std::memory_order_relaxed);
        const auto stamp = std::chrono::duration_cast<std::chrono::microseconds>(
            std::chrono::steady_clock::now().time_since_epoch()).count();

        const std::wstring name =
            L"supercopy_test_" + std::wstring(tag) + L"_" +
            std::to_wstring(static_cast<unsigned long>(GetCurrentProcessId())) + L"_" +
            std::to_wstring(stamp) + L"_" +
            std::to_wstring(static_cast<unsigned long>(index));

        m_path = supercopy::PathUtils::CombinePath(GetSystemTempPath(), name);
        supercopy::PathUtils::EnsureDirectoryExists(m_path);
    }

    ~TempDir() {
        RemoveDirectoryRecursive(m_path);
    }

    TempDir(const TempDir&) = delete;
    TempDir& operator=(const TempDir&) = delete;

    const std::wstring& Path() const { return m_path; }

private:
    std::wstring m_path;
};

} // namespace supercopy_test
