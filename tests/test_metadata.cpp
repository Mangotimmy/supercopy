#include "catch.hpp"
#include "core/MetadataHandler.h"
#include "core/PathUtils.h"
#include "test_temp_dir.h"

using namespace supercopy;

static void CreateFileWithContent(const std::wstring& path, const std::string& content) {
    HANDLE h = CreateFileW(
        PathUtils::ToExtendedPath(path).c_str(),
        GENERIC_WRITE,
        0,
        nullptr,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        nullptr
    );
    if (h != INVALID_HANDLE_VALUE) {
        DWORD written = 0;
        WriteFile(h, content.data(), static_cast<DWORD>(content.size()), &written, nullptr);
        CloseHandle(h);
    }
}

TEST_CASE("MetadataHandler File Attributes", "[Metadata]") {
    supercopy_test::TempDir tempDir(L"metadata_attrs");
    const std::wstring& dir = tempDir.Path();
    std::wstring testFile = PathUtils::CombinePath(dir, L"attrs_test.txt");
    CreateFileWithContent(testFile, "Attributes test data");

    SECTION("Set and retrieve Read-Only and Hidden attributes") {
        DWORD targetAttrs = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN;
        REQUIRE(MetadataHandler::SetAttributes(testFile, targetAttrs));

        DWORD retrieved = MetadataHandler::GetAttributes(testFile);
        REQUIRE((retrieved & FILE_ATTRIBUTE_READONLY) != 0);
        REQUIRE((retrieved & FILE_ATTRIBUTE_HIDDEN) != 0);

        // Clear Read-Only
        REQUIRE(MetadataHandler::ClearReadOnly(testFile));
        DWORD cleared = MetadataHandler::GetAttributes(testFile);
        REQUIRE((cleared & FILE_ATTRIBUTE_READONLY) == 0);
        REQUIRE((cleared & FILE_ATTRIBUTE_HIDDEN) != 0);

        // Reset to normal
        MetadataHandler::SetAttributes(testFile, FILE_ATTRIBUTE_NORMAL);
    }

    SECTION("Copy attributes between files") {
        std::wstring srcFile = PathUtils::CombinePath(dir, L"src_attrs.txt");
        std::wstring dstFile = PathUtils::CombinePath(dir, L"dst_attrs.txt");
        CreateFileWithContent(srcFile, "Source content");
        CreateFileWithContent(dstFile, "Destination content");

        MetadataHandler::SetAttributes(srcFile, FILE_ATTRIBUTE_HIDDEN);
        REQUIRE(MetadataHandler::CopyAttributes(srcFile, dstFile));

        DWORD dstAttrs = MetadataHandler::GetAttributes(dstFile);
        REQUIRE((dstAttrs & FILE_ATTRIBUTE_HIDDEN) != 0);

        MetadataHandler::SetAttributes(srcFile, FILE_ATTRIBUTE_NORMAL);
        MetadataHandler::SetAttributes(dstFile, FILE_ATTRIBUTE_NORMAL);
    }
}

TEST_CASE("MetadataHandler Timestamps", "[Metadata]") {
    supercopy_test::TempDir tempDir(L"metadata_times");
    const std::wstring& dir = tempDir.Path();
    std::wstring srcFile = PathUtils::CombinePath(dir, L"src_time.txt");
    std::wstring dstFile = PathUtils::CombinePath(dir, L"dst_time.txt");
    CreateFileWithContent(srcFile, "Timestamp source");
    CreateFileWithContent(dstFile, "Timestamp dest");

    // Set custom timestamps on src
    FILETIME ct{ 1000000, 2000000 };
    FILETIME at{ 3000000, 4000000 };
    FILETIME wt{ 5000000, 6000000 };

    REQUIRE(MetadataHandler::SetTimestamps(srcFile, &ct, &at, &wt));

    FILETIME readCt{}, readAt{}, readWt{};
    REQUIRE(MetadataHandler::GetTimestamps(srcFile, &readCt, &readAt, &readWt));
    REQUIRE(readCt.dwLowDateTime == ct.dwLowDateTime);
    REQUIRE(readCt.dwHighDateTime == ct.dwHighDateTime);
    REQUIRE(readWt.dwLowDateTime == wt.dwLowDateTime);
    REQUIRE(readWt.dwHighDateTime == wt.dwHighDateTime);

    // Copy timestamps to destination
    REQUIRE(MetadataHandler::CopyTimestamps(srcFile, dstFile));

    FILETIME dstCt{}, dstAt{}, dstWt{};
    REQUIRE(MetadataHandler::GetTimestamps(dstFile, &dstCt, &dstAt, &dstWt));
    REQUIRE(dstCt.dwLowDateTime == ct.dwLowDateTime);
    REQUIRE(dstCt.dwHighDateTime == ct.dwHighDateTime);
    REQUIRE(dstWt.dwLowDateTime == wt.dwLowDateTime);
    REQUIRE(dstWt.dwHighDateTime == wt.dwHighDateTime);
}
