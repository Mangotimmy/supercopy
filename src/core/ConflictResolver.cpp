#include "ConflictResolver.h"
#include "PathUtils.h"
#include <cwctype>

namespace supercopy {

std::wstring ConflictResolver::GenerateRenamedPath(const std::wstring& destPath) {
    std::wstring dir = PathUtils::GetParentDirectory(destPath);
    std::wstring ext = PathUtils::GetFileExtension(destPath);
    std::wstring stem = PathUtils::GetStem(destPath);

    std::wstring prefix = stem;
    int startIndex = 1;

    // Check if stem ends with " (N)"
    if (stem.length() > 3 && stem.back() == L')') {
        size_t openParen = stem.rfind(L" (");
        if (openParen != std::wstring::npos && openParen + 2 < stem.length() - 1) {
            bool allDigits = true;
            for (size_t i = openParen + 2; i < stem.length() - 1; ++i) {
                if (!iswdigit(stem[i])) {
                    allDigits = false;
                    break;
                }
            }
            if (allDigits) {
                try {
                    int parsed = std::stoi(stem.substr(openParen + 2, stem.length() - 1 - (openParen + 2)));
                    if (parsed > 0) {
                        prefix = stem.substr(0, openParen);
                        startIndex = parsed + 1;
                    }
                } catch (...) {
                    // Ignore parse error, use default
                }
            }
        }
    }

    for (int i = startIndex; i < 100000; ++i) {
        std::wstring newName = prefix + L" (" + std::to_wstring(i) + L")" + ext;
        std::wstring candidate = PathUtils::CombinePath(dir, newName);
        if (!PathUtils::FileExists(candidate) && !PathUtils::DirectoryExists(candidate)) {
            return candidate;
        }
    }

    // Fallback: append timestamp or counter
    return PathUtils::CombinePath(dir, prefix + L" (copy)" + ext);
}

ConflictResolution ConflictResolver::ResolveConflict(
    JobItem& item,
    ConflictPolicy policy,
    ConflictCallback askCallback
) {
    if (!PathUtils::FileExists(item.destination) && !PathUtils::DirectoryExists(item.destination)) {
        return ConflictResolution::Overwrite;
    }

    switch (policy) {
    case ConflictPolicy::Overwrite:
        return ConflictResolution::Overwrite;

    case ConflictPolicy::Skip:
        item.state = ItemState::Skipped;
        return ConflictResolution::Skip;

    case ConflictPolicy::Rename:
        item.destination = GenerateRenamedPath(item.destination);
        return ConflictResolution::Rename;

    case ConflictPolicy::Ask:
        if (askCallback) {
            ConflictResolution res = askCallback(item, item.destination);
            if (res == ConflictResolution::Rename) {
                item.destination = GenerateRenamedPath(item.destination);
            } else if (res == ConflictResolution::Skip) {
                item.state = ItemState::Skipped;
            } else if (res == ConflictResolution::Cancel) {
                item.state = ItemState::Cancelled;
            }
            return res;
        }
        // Fallback if no callback provided: default to Skip
        item.state = ItemState::Skipped;
        return ConflictResolution::Skip;
    }

    return ConflictResolution::Overwrite;
}

} // namespace supercopy
