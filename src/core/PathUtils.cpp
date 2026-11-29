#include "PathUtils.h"
#include "Common.h"
#include <shlwapi.h>
#include <algorithm>
#include <queue>

namespace supercopy {

static std::wstring TrimTrailingSlashes(const std::wstring& path) {
    if (path.length() <= 3 && path.find(L':') != std::wstring::npos) {
        // e.g. "C:\" or "C:"
        return path;
    }
    std::wstring result = path;
    while (result.length() > 1 && (result.back() == L'\\' || result.back() == L'/')) {
        result.pop_back();
    }
    return result;
}

static std::wstring ToLower(const std::wstring& s) {
    std::wstring out = s;
    std::transform(out.begin(), out.end(), out.begin(), ::towlower);
    return out;
}

std::wstring PathUtils::NormalizePath(const std::wstring& path, bool forceExtended) {
    if (path.empty()) {
        return L"";
    }

    std::wstring normalized = path;
    std::replace(normalized.begin(), normalized.end(), L'/', L'\\');

    // If it already has an extended prefix, return as is
    if (normalized.rfind(L"\\\\?\\", 0) == 0) {
        return normalized;
    }

    // Resolve relative path to absolute path
    wchar_t fullPath[32768];
    DWORD len = GetFullPathNameW(normalized.c_str(), 32768, fullPath, nullptr);
    if (len > 0 && len < 32768) {
        normalized = fullPath;
    }

    // Determine if extended prefix is needed
    if (forceExtended || normalized.length() >= 248) {
        return ToExtendedPath(normalized);
    }

    return normalized;
}

std::wstring PathUtils::ToExtendedPath(const std::wstring& path) {
    if (path.empty()) {
        return L"";
    }

    std::wstring p = path;
    std::replace(p.begin(), p.end(), L'/', L'\\');

    if (p.rfind(L"\\\\?\\", 0) == 0) {
        return p;
    }

    if (p.rfind(L"\\\\", 0) == 0) {
        // UNC path: \\server\share -> \\?\UNC\server\share
        return L"\\\\?\\UNC\\" + p.substr(2);
    }

    return L"\\\\?\\" + p;
}

std::wstring PathUtils::StripExtendedPrefix(const std::wstring& path) {
    if (path.rfind(L"\\\\?\\UNC\\", 0) == 0) {
        return L"\\\\" + path.substr(8);
    }
    if (path.rfind(L"\\\\?\\", 0) == 0) {
        return path.substr(4);
    }
    return path;
}

bool PathUtils::IsSamePath(const std::wstring& path1, const std::wstring& path2) {
    std::wstring p1 = ToLower(TrimTrailingSlashes(StripExtendedPrefix(NormalizePath(path1))));
    std::wstring p2 = ToLower(TrimTrailingSlashes(StripExtendedPrefix(NormalizePath(path2))));

    if (p1 == p2) {
        return true;
    }

    // If both files exist, check physical file equality via file index and volume serial number
    std::wstring ext1 = ToExtendedPath(path1);
    std::wstring ext2 = ToExtendedPath(path2);

    ScopedHandle h1(CreateFileW(
        ext1.c_str(),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
        nullptr
    ));

    ScopedHandle h2(CreateFileW(
        ext2.c_str(),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
        nullptr
    ));

    if (h1.IsValid() && h2.IsValid()) {
        BY_HANDLE_FILE_INFORMATION info1{};
        BY_HANDLE_FILE_INFORMATION info2{};
        if (GetFileInformationByHandle(h1.Get(), &info1) && GetFileInformationByHandle(h2.Get(), &info2)) {
            return (info1.dwVolumeSerialNumber == info2.dwVolumeSerialNumber &&
                    info1.nFileIndexHigh == info2.nFileIndexHigh &&
                    info1.nFileIndexLow == info2.nFileIndexLow);
        }
    }

    return false;
}

bool PathUtils::IsDestinationInsideSource(const std::wstring& source, const std::wstring& destination) {
    std::wstring src = ToLower(TrimTrailingSlashes(StripExtendedPrefix(NormalizePath(source))));
    std::wstring dst = ToLower(TrimTrailingSlashes(StripExtendedPrefix(NormalizePath(destination))));

    if (src.empty() || dst.empty()) {
        return false;
    }

    if (src == dst) {
        return true;
    }

    std::wstring prefix = src + L"\\";
    return dst.rfind(prefix, 0) == 0;
}

bool PathUtils::IsSameVolume(const std::wstring& path1, const std::wstring& path2) {
    std::wstring norm1 = NormalizePath(path1);
    std::wstring norm2 = NormalizePath(path2);

    wchar_t vol1[MAX_PATH + 1] = { 0 };
    wchar_t vol2[MAX_PATH + 1] = { 0 };

    if (!GetVolumePathNameW(norm1.c_str(), vol1, MAX_PATH) ||
        !GetVolumePathNameW(norm2.c_str(), vol2, MAX_PATH)) {
        return false;
    }

    return _wcsicmp(vol1, vol2) == 0;
}

bool PathUtils::GetAvailableDiskSpace(const std::wstring& path, uint64_t& availableBytes, uint64_t& totalBytes) {
    std::wstring checkPath = NormalizePath(path);

    // If path does not exist, walk up until an existing parent folder is found
    while (!checkPath.empty() && !DirectoryExists(checkPath) && !FileExists(checkPath)) {
        std::wstring parent = GetParentDirectory(checkPath);
        if (parent == checkPath) {
            break;
        }
        checkPath = parent;
    }

    if (checkPath.empty()) {
        return false;
    }

    ULARGE_INTEGER freeBytesCaller{};
    ULARGE_INTEGER total{};
    ULARGE_INTEGER totalFree{};

    if (GetDiskFreeSpaceExW(checkPath.c_str(), &freeBytesCaller, &total, &totalFree)) {
        availableBytes = freeBytesCaller.QuadPart;
        totalBytes = total.QuadPart;
        return true;
    }
    return false;
}

bool PathUtils::FileExists(const std::wstring& path) {
    std::wstring ext = ToExtendedPath(path);
    DWORD attrs = GetFileAttributesW(ext.c_str());
    return (attrs != INVALID_FILE_ATTRIBUTES) && !(attrs & FILE_ATTRIBUTE_DIRECTORY);
}

bool PathUtils::DirectoryExists(const std::wstring& path) {
    std::wstring ext = ToExtendedPath(path);
    DWORD attrs = GetFileAttributesW(ext.c_str());
    return (attrs != INVALID_FILE_ATTRIBUTES) && (attrs & FILE_ATTRIBUTE_DIRECTORY);
}

uint64_t PathUtils::GetFileSize(const std::wstring& path) {
    std::wstring ext = ToExtendedPath(path);
    WIN32_FILE_ATTRIBUTE_DATA data{};
    if (GetFileAttributesExW(ext.c_str(), GetFileExInfoStandard, &data)) {
        ULARGE_INTEGER sz;
        sz.LowPart = data.nFileSizeLow;
        sz.HighPart = data.nFileSizeHigh;
        return sz.QuadPart;
    }
    return 0;
}

bool PathUtils::EnsureDirectoryExists(const std::wstring& dirPath) {
    std::wstring clean = TrimTrailingSlashes(NormalizePath(dirPath));
    if (clean.empty() || DirectoryExists(clean)) {
        return true;
    }

    std::wstring parent = GetParentDirectory(clean);
    if (!parent.empty() && parent != clean) {
        EnsureDirectoryExists(parent);
    }

    std::wstring ext = ToExtendedPath(clean);
    if (CreateDirectoryW(ext.c_str(), nullptr)) {
        return true;
    }
    DWORD err = GetLastError();
    return (err == ERROR_ALREADY_EXISTS);
}

std::wstring PathUtils::CombinePath(const std::wstring& dir, const std::wstring& filename) {
    if (dir.empty()) {
        return filename;
    }
    if (filename.empty()) {
        return dir;
    }

    std::wstring result = dir;
    if (result.back() != L'\\' && result.back() != L'/') {
        result.push_back(L'\\');
    }
    if (filename.front() == L'\\' || filename.front() == L'/') {
        result.append(filename.substr(1));
    } else {
        result.append(filename);
    }
    return result;
}

std::wstring PathUtils::GetParentDirectory(const std::wstring& path) {
    std::wstring p = TrimTrailingSlashes(path);
    size_t pos = p.find_last_of(L"\\/");
    if (pos == std::wstring::npos) {
        return L"";
    }
    if (pos == 0) {
        return p.substr(0, 1);
    }
    // Handle "C:\" case
    if (pos == 2 && p[1] == L':') {
        return p.substr(0, 3);
    }
    return p.substr(0, pos);
}

std::wstring PathUtils::GetFileName(const std::wstring& path) {
    std::wstring p = TrimTrailingSlashes(path);
    size_t pos = p.find_last_of(L"\\/");
    if (pos == std::wstring::npos) {
        return p;
    }
    return p.substr(pos + 1);
}

std::wstring PathUtils::GetFileExtension(const std::wstring& path) {
    std::wstring name = GetFileName(path);
    size_t pos = name.find_last_of(L'.');
    if (pos == std::wstring::npos || pos == 0) {
        return L"";
    }
    return name.substr(pos);
}

std::wstring PathUtils::GetStem(const std::wstring& path) {
    std::wstring name = GetFileName(path);
    size_t pos = name.find_last_of(L'.');
    if (pos == std::wstring::npos || pos == 0) {
        return name;
    }
    return name.substr(0, pos);
}

bool PathUtils::ScanDirectory(
    const std::wstring& sourceRoot,
    const std::wstring& destRoot,
    JobKind kind,
    std::vector<JobItem>& outItems,
    uint64_t& nextId,
    std::atomic<bool>* cancelFlag
) {
    if (cancelFlag && cancelFlag->load()) {
        return false;
    }

    if (FileExists(sourceRoot)) {
        JobItem item;
        item.id = ++nextId;
        item.source = sourceRoot;
        if (DirectoryExists(destRoot) || (!destRoot.empty() && (destRoot.back() == L'\\' || destRoot.back() == L'/'))) {
            item.destination = CombinePath(destRoot, GetFileName(sourceRoot));
        } else {
            item.destination = destRoot;
        }
        item.size = GetFileSize(sourceRoot);
        item.kind = kind;
        item.state = ItemState::Queued;
        item.isDirectory = false;
        outItems.push_back(item);
        return true;
    }

    if (!DirectoryExists(sourceRoot)) {
        return false;
    }

    // Traverse directory BFS
    std::queue<std::wstring> dirsToVisit;
    dirsToVisit.push(sourceRoot);

    std::wstring cleanSrcRoot = TrimTrailingSlashes(NormalizePath(sourceRoot));

    while (!dirsToVisit.empty()) {
        if (cancelFlag && cancelFlag->load()) {
            return false;
        }

        std::wstring currentDir = dirsToVisit.front();
        dirsToVisit.pop();

        std::wstring searchPattern = CombinePath(ToExtendedPath(currentDir), L"*");

        WIN32_FIND_DATAW findData{};
        ScopedFindHandle findHandle(FindFirstFileW(searchPattern.c_str(), &findData));

        if (!findHandle.IsValid()) {
            continue;
        }

        do {
            if (cancelFlag && cancelFlag->load()) {
                return false;
            }

            if (wcscmp(findData.cFileName, L".") == 0 || wcscmp(findData.cFileName, L"..") == 0) {
                continue;
            }

            std::wstring itemSrc = CombinePath(currentDir, findData.cFileName);
            std::wstring cleanItemSrc = TrimTrailingSlashes(NormalizePath(itemSrc));

            // Compute relative path from root
            std::wstring relPath;
            if (cleanItemSrc.length() > cleanSrcRoot.length()) {
                relPath = cleanItemSrc.substr(cleanSrcRoot.length());
                if (!relPath.empty() && (relPath.front() == L'\\' || relPath.front() == L'/')) {
                    relPath = relPath.substr(1);
                }
            } else {
                relPath = findData.cFileName;
            }

            std::wstring itemDst = CombinePath(destRoot, relPath);

            JobItem item;
            item.id = ++nextId;
            item.source = itemSrc;
            item.destination = itemDst;
            item.kind = kind;
            item.state = ItemState::Queued;

            if (findData.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) {
                // Never follow junctions/symlinks or cloud reparse-point directories: a
                // junction pointing at one of its own ancestors would make this BFS loop
                // forever (outItems grows without bound -> OOM), and following links
                // duplicates content (P1-4, DESIGN.md §15). Skip the link itself; ordinary
                // files (including cloud placeholders) are still copied as data below.
                if (findData.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) {
                    continue;
                }
                item.isDirectory = true;
                item.size = 0;
                outItems.push_back(item);
                dirsToVisit.push(itemSrc);
            } else {
                item.isDirectory = false;
                ULARGE_INTEGER sz;
                sz.LowPart = findData.nFileSizeLow;
                sz.HighPart = findData.nFileSizeHigh;
                item.size = sz.QuadPart;
                outItems.push_back(item);
            }
        } while (FindNextFileW(findHandle.Get(), &findData));
    }

    return true;
}

} // namespace supercopy
