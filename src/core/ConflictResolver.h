#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <string>
#include "JobItem.h"

namespace supercopy {

class ConflictResolver {
public:
    // Generates a unique collision-free filename like "name (1).ext", "name (2).ext"
    static std::wstring GenerateRenamedPath(const std::wstring& destPath);

    // Resolves conflict based on policy and optional UI callback
    static ConflictResolution ResolveConflict(
        JobItem& item,
        ConflictPolicy policy,
        ConflictCallback askCallback = nullptr
    );
};

} // namespace supercopy
