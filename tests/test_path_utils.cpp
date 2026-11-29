#include "catch.hpp"
#include "core/PathUtils.h"
#include "test_temp_dir.h"

#include <string>
#include <vector>

using namespace supercopy;

static bool CreateDirectoryJunction(const std::wstring& linkPath, const std::wstring& targetPath) {
    std::wstring command = L"cmd.exe /c mklink /J \"" + linkPath + L"\" \"" + targetPath + L"\" >nul 2>&1";
    std::vector<wchar_t> commandLine(command.begin(), command.end());
    commandLine.push_back(L'\0');

    STARTUPINFOW startupInfo{};
    startupInfo.cb = sizeof(startupInfo);
    PROCESS_INFORMATION processInfo{};
    if (!CreateProcessW(nullptr, commandLine.data(), nullptr, nullptr, FALSE,
                        CREATE_NO_WINDOW, nullptr, nullptr, &startupInfo, &processInfo)) {
        return false;
    }
    WaitForSingleObject(processInfo.hProcess, 10000);
    DWORD exitCode = 1;
    GetExitCodeProcess(processInfo.hProcess, &exitCode);
    CloseHandle(processInfo.hProcess);
    CloseHandle(processInfo.hThread);
    return exitCode == 0 && PathUtils::DirectoryExists(linkPath);
}

static void CreateEmptyFile(const std::wstring& path) {
    HANDLE handle = CreateFileW(
        PathUtils::ToExtendedPath(path).c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL, nullptr);
    if (handle != INVALID_HANDLE_VALUE) {
        CloseHandle(handle);
    }
}

TEST_CASE("PathUtils Normalization & Prefixes", "[PathUtils]") {
    SECTION("Slash normalization") {
        std::wstring input = L"C:/folder/subfolder/file.txt";
        std::wstring norm = PathUtils::NormalizePath(input);
        REQUIRE(norm.find(L'/') == std::wstring::npos);
        REQUIRE(norm.find(L'\\') != std::wstring::npos);
    }

    SECTION("Extended path prefixing") {
        std::wstring path = L"C:\\Test\\Long\\Path.txt";
        std::wstring ext = PathUtils::ToExtendedPath(path);
        REQUIRE(ext.rfind(L"\\\\?\\C:\\", 0) == 0);

        std::wstring unc = L"\\\\server\\share\\file.txt";
        std::wstring extUnc = PathUtils::ToExtendedPath(unc);
        REQUIRE(extUnc.rfind(L"\\\\?\\UNC\\server\\share\\file.txt", 0) == 0);

        // Idempotence
        REQUIRE(PathUtils::ToExtendedPath(ext) == ext);
    }

    SECTION("Strip extended prefix") {
        std::wstring ext = L"\\\\?\\C:\\Test\\Path.txt";
        REQUIRE(PathUtils::StripExtendedPrefix(ext) == L"C:\\Test\\Path.txt");

        std::wstring extUnc = L"\\\\?\\UNC\\server\\share\\file.txt";
        REQUIRE(PathUtils::StripExtendedPrefix(extUnc) == L"\\\\server\\share\\file.txt");
    }
}

TEST_CASE("PathUtils Comparison and Relationships", "[PathUtils]") {
    SECTION("Case-insensitive path equality") {
        REQUIRE(PathUtils::IsSamePath(L"C:\\folder\\file.txt", L"c:\\FOLDER\\File.TXT"));
        REQUIRE(PathUtils::IsSamePath(L"\\\\?\\C:\\folder\\file.txt", L"C:\\folder\\file.txt"));
        REQUIRE_FALSE(PathUtils::IsSamePath(L"C:\\folder\\file1.txt", L"C:\\folder\\file2.txt"));
    }

    SECTION("Destination inside source detection (recursive self-copy guard)") {
        REQUIRE(PathUtils::IsDestinationInsideSource(L"C:\\Source", L"C:\\Source\\Subdir"));
        REQUIRE(PathUtils::IsDestinationInsideSource(L"C:\\Source", L"C:\\source\\SUBDIR\\deep"));
        REQUIRE(PathUtils::IsDestinationInsideSource(L"C:\\Source", L"C:\\Source"));
        REQUIRE_FALSE(PathUtils::IsDestinationInsideSource(L"C:\\Source", L"C:\\Source_Other"));
        REQUIRE_FALSE(PathUtils::IsDestinationInsideSource(L"C:\\Source", L"C:\\Dest"));
    }

    SECTION("Same volume detection") {
        REQUIRE(PathUtils::IsSameVolume(L"C:\\Folder1", L"C:\\Folder2"));
        // Cross volume (C: vs non-existent Z: will be different)
        REQUIRE_FALSE(PathUtils::IsSameVolume(L"C:\\Folder1", L"Z:\\Folder2"));
    }
}

TEST_CASE("PathUtils Path Component Helpers", "[PathUtils]") {
    SECTION("CombinePath") {
        REQUIRE(PathUtils::CombinePath(L"C:\\Dir", L"file.txt") == L"C:\\Dir\\file.txt");
        REQUIRE(PathUtils::CombinePath(L"C:\\Dir\\", L"file.txt") == L"C:\\Dir\\file.txt");
        REQUIRE(PathUtils::CombinePath(L"C:\\Dir", L"\\file.txt") == L"C:\\Dir\\file.txt");
    }

    SECTION("Parent, FileName, Stem, and Extension") {
        std::wstring path = L"C:\\Folder\\Document.tar.gz";
        REQUIRE(PathUtils::GetParentDirectory(path) == L"C:\\Folder");
        REQUIRE(PathUtils::GetFileName(path) == L"Document.tar.gz");
        REQUIRE(PathUtils::GetFileExtension(path) == L".gz");
        REQUIRE(PathUtils::GetStem(path) == L"Document.tar");

        std::wstring simple = L"C:\\Folder\\File.txt";
        REQUIRE(PathUtils::GetFileExtension(simple) == L".txt");
        REQUIRE(PathUtils::GetStem(simple) == L"File");

        std::wstring noExt = L"C:\\Folder\\README";
        REQUIRE(PathUtils::GetFileExtension(noExt) == L"");
        REQUIRE(PathUtils::GetStem(noExt) == L"README");
    }
}

TEST_CASE("PathUtils ScanDirectory Skips Reparse-Point Cycles (P1-4)", "[PathUtils][Regression]") {
    supercopy_test::TempDir tempDir(L"scan_cycle");
    const std::wstring& root = tempDir.Path();
    const std::wstring sourceRoot = PathUtils::CombinePath(root, L"source");
    const std::wstring destRoot = PathUtils::CombinePath(root, L"dest");
    REQUIRE(PathUtils::EnsureDirectoryExists(sourceRoot));

    const std::wstring payload = PathUtils::CombinePath(sourceRoot, L"payload.txt");
    CreateEmptyFile(payload);

    // Junction pointing back at its own ancestor: a scanner without a reparse guard would
    // enqueue it forever (P1-4). Junctions can be created without elevation.
    const std::wstring cycle = PathUtils::CombinePath(sourceRoot, L"cycle");
    if (!CreateDirectoryJunction(cycle, sourceRoot)) {
        WARN("Could not create a directory junction (mklink /J unavailable); skipping cycle check");
        return;
    }

    std::vector<JobItem> items;
    uint64_t nextId = 0;
    REQUIRE(PathUtils::ScanDirectory(sourceRoot, destRoot, JobKind::Copy, items, nextId));

    // Only the payload file is reported; the junction is neither followed nor copied.
    REQUIRE(items.size() == 1);
    REQUIRE_FALSE(items[0].isDirectory);
    REQUIRE(PathUtils::GetFileName(items[0].source) == L"payload.txt");
}
