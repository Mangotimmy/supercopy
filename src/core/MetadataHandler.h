#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <string>

namespace supercopy {

class MetadataHandler {
public:
    // Attributes
    static DWORD GetAttributes(const std::wstring& path);
    static bool SetAttributes(const std::wstring& path, DWORD attributes);
    static bool ClearReadOnly(const std::wstring& path);
    static bool CopyAttributes(const std::wstring& srcPath, const std::wstring& dstPath);

    // Timestamps (Creation, Last Access, Last Write)
    static bool GetTimestamps(
        const std::wstring& path,
        FILETIME* creationTime,
        FILETIME* lastAccessTime,
        FILETIME* lastWriteTime
    );
    static bool SetTimestamps(
        const std::wstring& path,
        const FILETIME* creationTime,
        const FILETIME* lastAccessTime,
        const FILETIME* lastWriteTime
    );
    static bool CopyTimestamps(const std::wstring& srcPath, const std::wstring& dstPath);

    // Security (ACL / Owner) - Best effort, never fails copy job
    static bool CopySecurityInfo(
        const std::wstring& srcPath,
        const std::wstring& dstPath,
        bool copyAcl,
        bool copyOwner
    );
};

} // namespace supercopy
