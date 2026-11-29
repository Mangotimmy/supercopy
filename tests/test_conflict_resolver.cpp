#include "catch.hpp"
#include "core/ConflictResolver.h"
#include "core/PathUtils.h"
#include "test_temp_dir.h"

using namespace supercopy;

static void CreateEmptyTestFile(const std::wstring& path) {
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
        CloseHandle(h);
    }
}

TEST_CASE("ConflictResolver Unique Rename Numbering", "[ConflictResolver]") {
    // Fresh directory per test invocation: renaming starts at (1) even when the test is
    // re-run or a previous SECTION left files behind (P1-2).
    supercopy_test::TempDir tempDir(L"conflict_rename");
    const std::wstring& dir = tempDir.Path();

    std::wstring original = PathUtils::CombinePath(dir, L"sample.txt");
    CreateEmptyTestFile(original);

    SECTION("First collision yields (1)") {
        std::wstring renamed1 = ConflictResolver::GenerateRenamedPath(original);
        REQUIRE(PathUtils::GetFileName(renamed1) == L"sample (1).txt");
    }

    SECTION("Subsequent collisions increment properly") {
        std::wstring f1 = PathUtils::CombinePath(dir, L"sample (1).txt");
        CreateEmptyTestFile(f1);

        std::wstring renamed2 = ConflictResolver::GenerateRenamedPath(original);
        REQUIRE(PathUtils::GetFileName(renamed2) == L"sample (2).txt");

        std::wstring f2 = PathUtils::CombinePath(dir, L"sample (2).txt");
        CreateEmptyTestFile(f2);

        std::wstring renamed3 = ConflictResolver::GenerateRenamedPath(original);
        REQUIRE(PathUtils::GetFileName(renamed3) == L"sample (3).txt");
    }

    SECTION("Collision on file already named (1)") {
        std::wstring f1 = PathUtils::CombinePath(dir, L"sample (1).txt");
        std::wstring renamed = ConflictResolver::GenerateRenamedPath(f1);
        REQUIRE(PathUtils::GetFileName(renamed) == L"sample (2).txt");
    }

    SECTION("File with no extension") {
        std::wstring noExt = PathUtils::CombinePath(dir, L"sample_noext");
        CreateEmptyTestFile(noExt);

        std::wstring renamed = ConflictResolver::GenerateRenamedPath(noExt);
        REQUIRE(PathUtils::GetFileName(renamed) == L"sample_noext (1)");
    }
}

TEST_CASE("ConflictResolver Policy Application", "[ConflictResolver]") {
    supercopy_test::TempDir tempDir(L"conflict_policy");
    const std::wstring& dir = tempDir.Path();

    std::wstring existing = PathUtils::CombinePath(dir, L"existing_policy.txt");
    CreateEmptyTestFile(existing);

    JobItem item;
    item.destination = existing;

    SECTION("Overwrite policy returns Overwrite") {
        ConflictResolution res = ConflictResolver::ResolveConflict(item, ConflictPolicy::Overwrite);
        REQUIRE(res == ConflictResolution::Overwrite);
        REQUIRE(item.destination == existing);
    }

    SECTION("Skip policy returns Skip and marks Skipped") {
        ConflictResolution res = ConflictResolver::ResolveConflict(item, ConflictPolicy::Skip);
        REQUIRE(res == ConflictResolution::Skip);
        REQUIRE(item.state == ItemState::Skipped);
    }

    SECTION("Rename policy updates destination to unique path") {
        ConflictResolution res = ConflictResolver::ResolveConflict(item, ConflictPolicy::Rename);
        REQUIRE(res == ConflictResolution::Rename);
        REQUIRE(item.destination != existing);
        REQUIRE(PathUtils::GetFileName(item.destination) == L"existing_policy (1).txt");
    }

    SECTION("Ask policy invokes callback") {
        bool callbackCalled = false;
        ConflictResolution res = ConflictResolver::ResolveConflict(
            item,
            ConflictPolicy::Ask,
            [&](const JobItem& /*it*/, const std::wstring& dest) -> ConflictResolution {
                callbackCalled = true;
                REQUIRE(dest == existing);
                return ConflictResolution::Rename;
            }
        );

        REQUIRE(callbackCalled);
        REQUIRE(res == ConflictResolution::Rename);
        REQUIRE(item.destination != existing);
    }
}
