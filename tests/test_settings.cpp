#include "catch.hpp"
#include "core/PathUtils.h"
#include "core/Settings.h"
#include "test_temp_dir.h"

#include <windows.h>

using namespace supercopy;

namespace {

std::wstring TempFile(const supercopy_test::TempDir& dir, const wchar_t* name) {
    return PathUtils::CombinePath(dir.Path(), name);
}

void RequireSettingsEqual(const Settings& actual, const Settings& expected) {
    REQUIRE(actual.workers == expected.workers);
    REQUIRE(actual.bufferBytes == expected.bufferBytes);
    REQUIRE(actual.smallFileBytes == expected.smallFileBytes);
    REQUIRE(actual.defaultConflictPolicy == expected.defaultConflictPolicy);
    REQUIRE(actual.verifyByDefault == expected.verifyByDefault);
    REQUIRE(actual.verifyAlgorithm.compare(expected.verifyAlgorithm) == 0);
    REQUIRE(actual.minimizeToTray == expected.minimizeToTray);
    REQUIRE(actual.closeToTray == expected.closeToTray);
    REQUIRE(actual.showNotifications == expected.showNotifications);
    REQUIRE(actual.soundEnabled == expected.soundEnabled);
    REQUIRE(actual.retryCount == expected.retryCount);
    REQUIRE(actual.retryDelayMs == expected.retryDelayMs);
    REQUIRE(actual.networkTimeoutMs == expected.networkTimeoutMs);
    REQUIRE(actual.preserveTimestamps == expected.preserveTimestamps);
    REQUIRE(actual.preserveAttributes == expected.preserveAttributes);
    REQUIRE(actual.preserveAcl == expected.preserveAcl);
    REQUIRE(actual.preserveOwner == expected.preserveOwner);
    REQUIRE(actual.logPath.compare(expected.logPath) == 0);
    REQUIRE(actual.logVerbosity == expected.logVerbosity);
    REQUIRE(actual.checkForUpdates == expected.checkForUpdates);
    REQUIRE(actual.updateFeedUrl.compare(expected.updateFeedUrl) == 0);
}

} // namespace

TEST_CASE("Settings defaults match the documented policy", "[Settings]") {
    const Settings defaults = Settings::Defaults();
    REQUIRE(defaults.workers == 0); // auto
    REQUIRE(defaults.bufferBytes == 1024ull * 1024ull);
    REQUIRE(defaults.smallFileBytes == 256ull * 1024ull);
    REQUIRE(defaults.defaultConflictPolicy == ConflictPolicy::Overwrite);
    REQUIRE_FALSE(defaults.verifyByDefault);
    REQUIRE(defaults.verifyAlgorithm.compare(L"SHA256") == 0);
    REQUIRE_FALSE(defaults.minimizeToTray);
    REQUIRE_FALSE(defaults.closeToTray);
    REQUIRE(defaults.showNotifications);
    // DESIGN section 12: sound is OFF by default.
    REQUIRE_FALSE(defaults.soundEnabled);
    REQUIRE(defaults.retryCount == 3);
    REQUIRE(defaults.retryDelayMs == 500);
    REQUIRE(defaults.networkTimeoutMs == 30000);
    REQUIRE(defaults.preserveTimestamps);
    REQUIRE(defaults.preserveAttributes);
    REQUIRE_FALSE(defaults.preserveAcl);
    REQUIRE_FALSE(defaults.preserveOwner);
    REQUIRE(defaults.logPath.empty());
    REQUIRE(defaults.logVerbosity == 0);
    REQUIRE_FALSE(defaults.checkForUpdates);
}

TEST_CASE("Settings JSON roundtrip preserves every field", "[Settings]") {
    Settings custom;
    custom.workers = 7;
    custom.bufferBytes = 4ull * 1024ull * 1024ull;
    custom.smallFileBytes = 64ull * 1024ull;
    custom.defaultConflictPolicy = ConflictPolicy::Rename;
    custom.verifyByDefault = true;
    custom.verifyAlgorithm = L"SHA256";
    custom.minimizeToTray = true;
    custom.closeToTray = true;
    custom.showNotifications = false;
    custom.soundEnabled = false; // stays off unless explicitly enabled
    custom.retryCount = 5;
    custom.retryDelayMs = 750;
    custom.networkTimeoutMs = 45000;
    custom.preserveTimestamps = false;
    custom.preserveAttributes = true;
    custom.preserveAcl = true;
    custom.preserveOwner = true;
    custom.logPath = L"C:\\Logs\\SuperCopy\\copy.log";
    custom.logVerbosity = 2;
    custom.checkForUpdates = true;
    custom.updateFeedUrl = L"https://github.com/example/supercopy/releases/latest";

    const std::string json = custom.ToJson();
    Settings parsed;
    std::wstring error;
    REQUIRE(Settings::FromJson(json, parsed, &error));
    REQUIRE(error.empty());
    RequireSettingsEqual(parsed, custom);

    // UTF-8 text must survive (the JSON file is encoded as UTF-8).
    Settings unicode;
    unicode.logPath = L"C:\\\u65E5\u8A8C\\\u8907\u88FD.log";
    Settings unicodeParsed;
    REQUIRE(Settings::FromJson(unicode.ToJson(), unicodeParsed));
    REQUIRE(unicodeParsed.logPath.compare(unicode.logPath) == 0);
}

TEST_CASE("Settings JSON keeps defaults for missing keys", "[Settings]") {
    Settings parsed;
    std::wstring error;
    REQUIRE(Settings::FromJson("{\"workers\": 4}", parsed, &error));
    REQUIRE(parsed.workers == 4);
    REQUIRE(parsed.bufferBytes == 1024ull * 1024ull);
    REQUIRE_FALSE(parsed.soundEnabled);
    REQUIRE(parsed.defaultConflictPolicy == ConflictPolicy::Overwrite);
}

TEST_CASE("Settings JSON ignores unknown keys (forward compatibility)", "[Settings]") {
    const std::string json =
        "{\"schemaVersion\": 99, \"futureFeature\": {\"nested\": [1, 2, {\"x\": null}]},"
        " \"workers\": 2, \"anotherFuture\": [true, false], \"logVerbosity\": 1}";
    Settings parsed;
    std::wstring error;
    REQUIRE(Settings::FromJson(json, parsed, &error));
    REQUIRE(parsed.workers == 2);
    REQUIRE(parsed.logVerbosity == 1);
}

TEST_CASE("Settings JSON rejects malformed input", "[Settings]") {
    Settings parsed;
    std::wstring error;
    REQUIRE_FALSE(Settings::FromJson("", parsed, &error));
    REQUIRE_FALSE(error.empty());
    REQUIRE_FALSE(Settings::FromJson("{", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"workers\": \"4\"}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"soundEnabled\": 1}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"workers\": 4,}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"workers\": 4} trailing", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"defaultConflictPolicy\": \"askMe\"}", parsed, &error));
}

TEST_CASE("Settings clamp out-of-range persisted values", "[Settings]") {
    const std::string json =
        "{\"workers\": 99, \"bufferBytes\": 1, \"smallFileBytes\": 999999999,"
        " \"retryCount\": 99, \"retryDelayMs\": 999999, \"networkTimeoutMs\": 5,"
        " \"logVerbosity\": 99, \"verifyAlgorithm\": \"md5\"}";
    Settings parsed;
    std::wstring error;
    REQUIRE(Settings::FromJson(json, parsed, &error));
    REQUIRE(parsed.workers == 32);
    REQUIRE(parsed.bufferBytes == 256ull * 1024ull);
    REQUIRE(parsed.smallFileBytes == 16ull * 1024ull * 1024ull);
    REQUIRE(parsed.retryCount == 10);
    REQUIRE(parsed.retryDelayMs == 60000u);
    REQUIRE(parsed.networkTimeoutMs == 1000u);
    REQUIRE(parsed.logVerbosity == 3);
    REQUIRE(parsed.verifyAlgorithm.compare(L"SHA256") == 0);
}

TEST_CASE("Settings conflict policy names roundtrip", "[Settings]") {
    const ConflictPolicy policies[] = { ConflictPolicy::Overwrite, ConflictPolicy::Skip,
                                        ConflictPolicy::Rename };
    for (const ConflictPolicy policy : policies) {
        const std::string name = Settings::ConflictPolicyToName(policy);
        bool recognized = false;
        REQUIRE(Settings::ConflictPolicyFromName(name, &recognized) == policy);
        REQUIRE(recognized);
    }
    bool recognized = true;
    REQUIRE(Settings::ConflictPolicyFromName("nonsense", &recognized) ==
            ConflictPolicy::Overwrite);
    REQUIRE_FALSE(recognized);
    // Ask is a valid engine policy but deliberately not offered by the Phase-1 settings UI.
    REQUIRE(Settings::ConflictPolicyFromName("ask", &recognized) == ConflictPolicy::Ask);
    REQUIRE(recognized);
}

TEST_CASE("Settings save/load file roundtrip", "[Settings]") {
    supercopy_test::TempDir dir(L"settings");
    const std::wstring path = TempFile(dir, L"settings.json");

    Settings saved;
    saved.workers = 3;
    saved.closeToTray = true;
    saved.minimizeToTray = true;
    saved.soundEnabled = false;
    saved.defaultConflictPolicy = ConflictPolicy::Skip;
    saved.verifyByDefault = true;
    saved.logPath = L"C:\\Temp\\sc.log";
    REQUIRE(saved.SaveToFile(path));

    Settings loaded;
    std::wstring error;
    REQUIRE(Settings::LoadFromFile(path, loaded, &error));
    REQUIRE(error.empty());
    RequireSettingsEqual(loaded, saved);

    // No temporary file may be left behind by the atomic save.
    REQUIRE_FALSE(PathUtils::FileExists(path + L".tmp"));
}

TEST_CASE("Settings load of a missing file yields defaults", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_missing");
    const std::wstring path = TempFile(dir, L"does_not_exist.json");
    Settings loaded;
    std::wstring error;
    REQUIRE(Settings::LoadFromFile(path, loaded, &error));
    REQUIRE(error.empty());
    REQUIRE_FALSE(loaded.soundEnabled);
    REQUIRE(loaded.workers == 0);
}

TEST_CASE("Settings load of an empty file reports an error and falls back", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_empty");
    const std::wstring path = TempFile(dir, L"empty.json");
    HANDLE file = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                              FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(file != INVALID_HANDLE_VALUE);
    CloseHandle(file);

    Settings loaded;
    loaded.workers = 9;
    std::wstring error;
    REQUIRE_FALSE(Settings::LoadFromFile(path, loaded, &error));
    REQUIRE_FALSE(error.empty());
    REQUIRE(loaded.workers == 0); // defaults after a failed parse
    REQUIRE_FALSE(loaded.soundEnabled);
}


TEST_CASE("Settings JSON accepts a UTF-8 BOM", "[Settings]") {
    std::string json;
    json.push_back(static_cast<char>(0xEF));
    json.push_back(static_cast<char>(0xBB));
    json.push_back(static_cast<char>(0xBF));
    json += "{\"workers\": 6}";
    Settings parsed;
    std::wstring error;
    REQUIRE(Settings::FromJson(json, parsed, &error));
    REQUIRE(parsed.workers == 6);
}

TEST_CASE("Settings JSON rejects invalid UTF-8, NUL and bad surrogates", "[Settings]") {
    Settings parsed;
    std::wstring error;
    std::string invalidUtf8 = "{\"logPath\": \"";
    invalidUtf8.push_back(static_cast<char>(0xFF));
    invalidUtf8 += "\"}";
    REQUIRE_FALSE(Settings::FromJson(invalidUtf8, parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"logPath\": \"a\\u0000b\"}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"logPath\": \"\\uD800\"}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"logPath\": \"\\uDC00\"}", parsed, &error));

    REQUIRE(Settings::FromJson("{\"logPath\": \"\\u65E5\\u8A8C\"}", parsed, &error));
    REQUIRE(parsed.logPath.compare(L"\u65E5\u8A8C") == 0);
}

TEST_CASE("Settings JSON rejects excessive nesting and documents duplicate keys", "[Settings]") {
    std::string deep = "{\"future\": ";
    for (int index = 0; index < 40; ++index) {
        deep += '[';
    }
    deep += '1';
    for (int index = 0; index < 40; ++index) {
        deep += ']';
    }
    deep += '}';
    Settings parsed;
    std::wstring error;
    REQUIRE_FALSE(Settings::FromJson(deep, parsed, &error));
    REQUIRE(error.find(L"nesting") != std::wstring::npos);

    // Duplicate keys: last occurrence wins.
    REQUIRE(Settings::FromJson("{\"workers\": 2, \"workers\": 7}", parsed, &error));
    REQUIRE(parsed.workers == 7);
}

TEST_CASE("Settings preserves a persisted Ask conflict policy", "[Settings]") {
    Settings withAsk;
    withAsk.defaultConflictPolicy = ConflictPolicy::Ask;
    const std::string json = withAsk.ToJson();
    REQUIRE(json.find("\"ask\"") != std::string::npos);
    Settings parsed;
    REQUIRE(Settings::FromJson(json, parsed));
    REQUIRE(parsed.defaultConflictPolicy == ConflictPolicy::Ask);
}

TEST_CASE("Settings backs up a corrupt file instead of overwriting it", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_backup");
    const std::wstring path = TempFile(dir, L"settings.json");
    HANDLE handle = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                                FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(handle != INVALID_HANDLE_VALUE);
    const char garbage[] = "this is not json";
    DWORD written = 0;
    REQUIRE(WriteFile(handle, garbage, sizeof(garbage) - 1, &written, nullptr) != FALSE);
    CloseHandle(handle);

    REQUIRE(Settings::BackupCorruptFile(path));
    REQUIRE_FALSE(PathUtils::FileExists(path));
    REQUIRE(PathUtils::FileExists(path + L".bad"));

    // A second backup gets a distinct name and never overwrites the first.
    HANDLE second = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                                FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(second != INVALID_HANDLE_VALUE);
    CloseHandle(second);
    REQUIRE(Settings::BackupCorruptFile(path));
    REQUIRE(PathUtils::FileExists(path + L".bad.1"));
}

TEST_CASE("Settings sweeps stale temp files on save", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_sweep");
    const std::wstring path = TempFile(dir, L"settings.json");
    const std::wstring stale = path + L".4242.7.tmp";
    HANDLE handle = CreateFileW(stale.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                                FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(handle != INVALID_HANDLE_VALUE);
    CloseHandle(handle);
    HANDLE attributes = CreateFileW(stale.c_str(), FILE_WRITE_ATTRIBUTES, 0, nullptr,
                                    OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(attributes != INVALID_HANDLE_VALUE);
    SYSTEMTIME oldTime{};
    oldTime.wYear = 2000;
    oldTime.wMonth = 1;
    oldTime.wDay = 1;
    FILETIME oldFileTime{};
    REQUIRE(SystemTimeToFileTime(&oldTime, &oldFileTime) != FALSE);
    REQUIRE(SetFileTime(attributes, &oldFileTime, &oldFileTime, &oldFileTime) != FALSE);
    CloseHandle(attributes);

    Settings settings;
    settings.workers = 2;
    REQUIRE(settings.SaveToFile(path));
    REQUIRE_FALSE(PathUtils::FileExists(stale));
    REQUIRE(PathUtils::FileExists(path));
}

TEST_CASE("Settings file APIs accept relative paths", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_relative");
    struct CwdGuard {
        wchar_t previous[MAX_PATH] = { 0 };
        CwdGuard() { GetCurrentDirectoryW(MAX_PATH, previous); }
        ~CwdGuard() { SetCurrentDirectoryW(previous); }
    } guard;
    REQUIRE(SetCurrentDirectoryW(dir.Path().c_str()) != FALSE);

    Settings saved;
    saved.workers = 5;
    REQUIRE(saved.SaveToFile(L"relative_settings.json"));
    Settings loaded;
    std::wstring error;
    REQUIRE(Settings::LoadFromFile(L"relative_settings.json", loaded, &error));
    REQUIRE(loaded.workers == 5);
    REQUIRE(error.empty());
}

TEST_CASE("Settings save fails cleanly when the target is locked", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_locked");
    const std::wstring path = TempFile(dir, L"settings.json");
    Settings original;
    original.workers = 4;
    REQUIRE(original.SaveToFile(path));

    HANDLE lock = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                              OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(lock != INVALID_HANDLE_VALUE);
    Settings updated;
    updated.workers = 9;
    std::wstring error;
    REQUIRE_FALSE(updated.SaveToFile(path, &error));
    REQUIRE_FALSE(error.empty());
    CloseHandle(lock);

    Settings loaded;
    REQUIRE(Settings::LoadFromFile(path, loaded));
    REQUIRE(loaded.workers == 4);
    REQUIRE_FALSE(PathUtils::FileExists(path + L".tmp"));
}

TEST_CASE("Settings file load tolerates a UTF-8 BOM", "[Settings]") {
    supercopy_test::TempDir dir(L"settings_bom");
    const std::wstring path = TempFile(dir, L"settings.json");
    HANDLE handle = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                                FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(handle != INVALID_HANDLE_VALUE);
    const unsigned char prefix[] = { 0xEF, 0xBB, 0xBF };
    DWORD written = 0;
    REQUIRE(WriteFile(handle, prefix, 3, &written, nullptr) != FALSE);
    const char json[] = "{\"workers\": 8}";
    REQUIRE(WriteFile(handle, json, sizeof(json) - 1, &written, nullptr) != FALSE);
    CloseHandle(handle);

    Settings loaded;
    std::wstring error;
    REQUIRE(Settings::LoadFromFile(path, loaded, &error));
    REQUIRE(loaded.workers == 8);
    REQUIRE(error.empty());
}

TEST_CASE("Settings rejects values of the wrong JSON type", "[Settings]") {
    Settings parsed;
    std::wstring error;
    REQUIRE_FALSE(Settings::FromJson("{\"bufferBytes\": -5}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"showNotifications\": \"yes\"}", parsed, &error));
    REQUIRE_FALSE(Settings::FromJson("{\"defaultConflictPolicy\": 3}", parsed, &error));
}
