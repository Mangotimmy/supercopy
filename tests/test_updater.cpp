#include "catch.hpp"
#include "core/PathUtils.h"
#include "core/Updater.h"
#include "test_temp_dir.h"

#include <windows.h>

#include <chrono>

using namespace supercopy;

TEST_CASE("Updater semantic version ordering", "[Updater]") {
    REQUIRE(Updater::IsNewerVersion(L"1.0.1", L"1.0.0"));
    REQUIRE(Updater::IsNewerVersion(L"v1.2.0", L"1.1.9"));
    REQUIRE(Updater::IsNewerVersion(L"2.0.0", L"1.99.99"));
    REQUIRE(Updater::IsNewerVersion(L"1.0.0", L"1.0.0-beta"));
    REQUIRE(Updater::IsNewerVersion(L"1.0.0-beta.2", L"1.0.0-beta.1"));
    REQUIRE(Updater::IsNewerVersion(L"1.0.0-rc.1", L"1.0.0-beta.9"));
    REQUIRE_FALSE(Updater::IsNewerVersion(L"1.0.0", L"1.0.0"));
    REQUIRE_FALSE(Updater::IsNewerVersion(L"1.0.0", L"1.0.1"));
    REQUIRE_FALSE(Updater::IsNewerVersion(L"1.0.0-beta", L"1.0.0"));
    REQUIRE_FALSE(Updater::IsNewerVersion(L"not-a-version", L"1.0.0"));
    REQUIRE(Updater::VersionFromTag(L"v2.3.4").compare(L"2.3.4") == 0);
    REQUIRE(Updater::VersionFromTag(L"2.3.4").compare(L"2.3.4") == 0);
}

TEST_CASE("Updater parses a GitHub latest-release response", "[Updater]") {
    const std::string json =
        "{\"tag_name\": \"v1.2.3\","
        "\"html_url\": \"https://github.com/example/supercopy/releases/tag/v1.2.3\","
        "\"assets\": ["
        "{\"name\": \"checksums.txt\", \"browser_download_url\": \"https://x/checksums.txt\"},"
        "{\"name\": \"SuperCopy-win-x64.exe\", \"browser_download_url\": \"https://x/SuperCopy-win-x64.exe\"}"
        "]}";
    std::wstring tag;
    std::wstring assetName;
    std::wstring assetUrl;
    REQUIRE(Updater::ParseLatestReleaseJson(json, tag, assetName, assetUrl));
    REQUIRE(tag.compare(L"v1.2.3") == 0);
    REQUIRE(assetName.compare(L"SuperCopy-win-x64.exe") == 0);
    REQUIRE(assetUrl.compare(L"https://x/SuperCopy-win-x64.exe") == 0);
}

TEST_CASE("Updater SHA-256 verification", "[Updater]") {
    supercopy_test::TempDir dir(L"updater_sha");
    const std::wstring file = PathUtils::CombinePath(dir.Path(), L"payload.bin");
    HANDLE handle = CreateFileW(file.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                                FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(handle != INVALID_HANDLE_VALUE);
    const char content[] = "abc";
    DWORD written = 0;
    REQUIRE(WriteFile(handle, content, 3, &written, nullptr) != FALSE);
    REQUIRE(written == 3);
    CloseHandle(handle);

    REQUIRE(Updater::VerifySha256(
        file, L"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    REQUIRE(Updater::VerifySha256(
        file, L"BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"));
    REQUIRE_FALSE(Updater::VerifySha256(
        file, L"0000000000000000000000000000000000000000000000000000000000000000"));
    REQUIRE_FALSE(Updater::VerifySha256(file, L"short"));
    REQUIRE_FALSE(Updater::VerifySha256(PathUtils::CombinePath(dir.Path(), L"missing.bin"),
                                        L"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
}


TEST_CASE("Updater honours cancellation before and during a request", "[Updater]") {
    UpdaterCancel cancel;
    cancel.stop.store(true);
    UpdateInfo info;
    std::wstring error;
    const auto start = std::chrono::steady_clock::now();
    REQUIRE_FALSE(Updater::CheckForUpdate(L"https://example.invalid/latest", L"1.0.0", info,
                                          error, &cancel));
    REQUIRE(error.find(L"cancelled") != std::wstring::npos);
    REQUIRE(std::chrono::steady_clock::now() - start < std::chrono::seconds(3));

    supercopy_test::TempDir dir(L"updater_cancel");
    const std::wstring dest = PathUtils::CombinePath(dir.Path(), L"cancelled.exe");
    error.clear();
    REQUIRE_FALSE(Updater::DownloadFile(L"https://example.invalid/x.exe", dest, error, &cancel));
    REQUIRE(error.find(L"cancelled") != std::wstring::npos);
    REQUIRE_FALSE(PathUtils::FileExists(dest));
}

TEST_CASE("Updater is offline-safe and rejects non-HTTPS URLs", "[Updater]") {
    UpdateInfo info;
    std::wstring error;
    REQUIRE_FALSE(Updater::CheckForUpdate(std::wstring(), L"1.0.0", info, error));
    REQUIRE_FALSE(error.empty());

    supercopy_test::TempDir dir(L"updater_download");
    const std::wstring dest = PathUtils::CombinePath(dir.Path(), L"update.exe");
    error.clear();
    REQUIRE_FALSE(Updater::DownloadFile(L"http://example.com/update.exe", dest, error));
    REQUIRE(error.find(L"HTTPS") != std::wstring::npos);
    REQUIRE_FALSE(PathUtils::FileExists(dest));
}
