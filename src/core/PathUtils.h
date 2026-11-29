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
#include <cstdint>
#include <atomic>
#include "JobItem.h"

namespace supercopy {

class PathUtils {
public:
    // Normalizes path: converts forward slashes to backslashes, resolves relative paths.
    // If path exceeds MAX_PATH (260) or forceExtended is true, prefixes with \\?\ or \\?\UNC\ prefix.
    static std::wstring NormalizePath(const std::wstring& path, bool forceExtended = false);

    // Explicitly adds \\?\ or \\?\UNC\ extended prefix if not present
    static std::wstring ToExtendedPath(const std::wstring& path);

    // Strips \\?\ or \\?\UNC\ extended prefix if present
    static std::wstring StripExtendedPrefix(const std::wstring& path);

    // Checks if source and destination point to the same physical file or path
    static bool IsSamePath(const std::wstring& path1, const std::wstring& path2);

    // Checks if destination is located inside source directory (preventing recursive self-copy)
    static bool IsDestinationInsideSource(const std::wstring& source, const std::wstring& destination);

    // Checks if both paths are located on the same volume (enabling MoveFileEx fast rename)
    static bool IsSameVolume(const std::wstring& path1, const std::wstring& path2);

    // Checks available and total disk space for the target path
    static bool GetAvailableDiskSpace(const std::wstring& path, uint64_t& availableBytes, uint64_t& totalBytes);

    // File / Directory query and creation
    static bool FileExists(const std::wstring& path);
    static bool DirectoryExists(const std::wstring& path);
    static uint64_t GetFileSize(const std::wstring& path);
    static bool EnsureDirectoryExists(const std::wstring& dirPath);

    // Path manipulation helpers
    static std::wstring CombinePath(const std::wstring& dir, const std::wstring& filename);
    static std::wstring GetParentDirectory(const std::wstring& path);
    static std::wstring GetFileName(const std::wstring& path);
    static std::wstring GetFileExtension(const std::wstring& path);
    static std::wstring GetStem(const std::wstring& path);

    // Traversal and job item collection
    static bool ScanDirectory(
        const std::wstring& sourceRoot,
        const std::wstring& destRoot,
        JobKind kind,
        std::vector<JobItem>& outItems,
        uint64_t& nextId,
        std::atomic<bool>* cancelFlag = nullptr
    );
};

} // namespace supercopy
