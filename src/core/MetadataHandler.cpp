#include "MetadataHandler.h"
#include "PathUtils.h"
#include "Common.h"
#include <aclapi.h>

namespace supercopy {

DWORD MetadataHandler::GetAttributes(const std::wstring& path) {
    std::wstring ext = PathUtils::ToExtendedPath(path);
    return GetFileAttributesW(ext.c_str());
}

bool MetadataHandler::SetAttributes(const std::wstring& path, DWORD attributes) {
    std::wstring ext = PathUtils::ToExtendedPath(path);
    return SetFileAttributesW(ext.c_str(), attributes) != FALSE;
}

bool MetadataHandler::ClearReadOnly(const std::wstring& path) {
    DWORD attrs = GetAttributes(path);
    if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY)) {
        return SetAttributes(path, attrs & ~static_cast<DWORD>(FILE_ATTRIBUTE_READONLY));
    }
    return true;
}

bool MetadataHandler::CopyAttributes(const std::wstring& srcPath, const std::wstring& dstPath) {
    DWORD srcAttrs = GetAttributes(srcPath);
    if (srcAttrs == INVALID_FILE_ATTRIBUTES) {
        return false;
    }

    // Mask out system-managed attributes that shouldn't be directly set
    DWORD settable = srcAttrs & (
        FILE_ATTRIBUTE_READONLY |
        FILE_ATTRIBUTE_HIDDEN |
        FILE_ATTRIBUTE_SYSTEM |
        FILE_ATTRIBUTE_ARCHIVE |
        FILE_ATTRIBUTE_TEMPORARY |
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
    );

    if (settable == 0) {
        settable = FILE_ATTRIBUTE_NORMAL;
    }

    return SetAttributes(dstPath, settable);
}

bool MetadataHandler::GetTimestamps(
    const std::wstring& path,
    FILETIME* creationTime,
    FILETIME* lastAccessTime,
    FILETIME* lastWriteTime
) {
    std::wstring ext = PathUtils::ToExtendedPath(path);
    ScopedHandle handle(CreateFileW(
        ext.c_str(),
        GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
        nullptr
    ));

    if (!handle.IsValid()) {
        return false;
    }

    return GetFileTime(handle.Get(), creationTime, lastAccessTime, lastWriteTime) != FALSE;
}

bool MetadataHandler::SetTimestamps(
    const std::wstring& path,
    const FILETIME* creationTime,
    const FILETIME* lastAccessTime,
    const FILETIME* lastWriteTime
) {
    std::wstring ext = PathUtils::ToExtendedPath(path);
    ScopedHandle handle(CreateFileW(
        ext.c_str(),
        FILE_WRITE_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
        nullptr
    ));

    if (!handle.IsValid()) {
        return false;
    }

    return SetFileTime(handle.Get(), creationTime, lastAccessTime, lastWriteTime) != FALSE;
}

bool MetadataHandler::CopyTimestamps(const std::wstring& srcPath, const std::wstring& dstPath) {
    FILETIME ct{}, at{}, wt{};
    if (!GetTimestamps(srcPath, &ct, &at, &wt)) {
        return false;
    }
    return SetTimestamps(dstPath, &ct, &at, &wt);
}

bool MetadataHandler::CopySecurityInfo(
    const std::wstring& srcPath,
    const std::wstring& dstPath,
    bool copyAcl,
    bool copyOwner
) {
    SECURITY_INFORMATION secInfo = 0;
    if (copyAcl) {
        secInfo |= DACL_SECURITY_INFORMATION;
    }
    if (copyOwner) {
        secInfo |= (OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION);
    }

    if (secInfo == 0) {
        return true;
    }

    std::wstring srcExt = PathUtils::ToExtendedPath(srcPath);
    std::wstring dstExt = PathUtils::ToExtendedPath(dstPath);

    PSID pSidOwner = nullptr;
    PSID pSidGroup = nullptr;
    PACL pDacl = nullptr;
    PSECURITY_DESCRIPTOR pSD = nullptr;

    DWORD res = GetNamedSecurityInfoW(
        srcExt.c_str(),
        SE_FILE_OBJECT,
        secInfo,
        copyOwner ? &pSidOwner : nullptr,
        copyOwner ? &pSidGroup : nullptr,
        copyAcl ? &pDacl : nullptr,
        nullptr,
        &pSD
    );

    if (res != ERROR_SUCCESS || !pSD) {
        return false;
    }

    DWORD setRes = SetNamedSecurityInfoW(
        const_cast<LPWSTR>(dstExt.c_str()),
        SE_FILE_OBJECT,
        secInfo,
        copyOwner ? pSidOwner : nullptr,
        copyOwner ? pSidGroup : nullptr,
        copyAcl ? pDacl : nullptr,
        nullptr
    );

    LocalFree(pSD);
    return setRes == ERROR_SUCCESS;
}

} // namespace supercopy
