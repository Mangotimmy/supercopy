#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <cstdint>
#include <string>

#include "JobItem.h"

namespace supercopy {

// Persisted application settings (DESIGN.md section 12).
//
// The file format is standard JSON (object with scalar fields), byte-compatible with what
// nlohmann/json would write for the same values, but parsing/writing is implemented locally so
// the shipped binary stays dependency-free (no runtime/third-party libraries).
// Storage: %APPDATA%\\SuperCopy\\settings.json.
struct Settings {
    // ---- General ----
    int workers = 0;  // 0 = auto (hardware_concurrency clamped 1..32)
    uint64_t bufferBytes = 1024ull * 1024ull;
    uint64_t smallFileBytes = 256ull * 1024ull;
    ConflictPolicy defaultConflictPolicy = ConflictPolicy::Overwrite;
    bool verifyByDefault = false;
    // The engine currently verifies with SHA-256; the field is kept for forward compatibility.
    std::wstring verifyAlgorithm = L"SHA256";

    // ---- Behavior ----
    bool minimizeToTray = false;
    bool closeToTray = false;
    bool showNotifications = true;
    bool soundEnabled = false;  // DESIGN: sounds OFF by default (visual-only app)

    // ---- Transfer ----
    int retryCount = 3;
    uint32_t retryDelayMs = 500;
    uint32_t networkTimeoutMs = 30000;

    // ---- Advanced ----
    bool preserveTimestamps = true;
    bool preserveAttributes = true;
    bool preserveAcl = false;
    bool preserveOwner = false;
    std::wstring logPath;
    int logVerbosity = 0;

    // ---- Update (persisted now, feature lands later) ----
    bool checkForUpdates = false;
    std::wstring updateFeedUrl;

    // Restricts every field to its supported range and normalizes enums/algorithms.
    void Clamp();

    static Settings Defaults();

    // %APPDATA%\\SuperCopy\\settings.json (falls back to the user profile/temp when needed).
    static std::wstring DefaultStoragePath();
    static std::wstring DefaultConfigDirectory();

    // Serialization. ToJson returns UTF-8 object text ending with a newline.
    std::string ToJson() const;
    static bool FromJson(const std::string& json, Settings& out, std::wstring* error = nullptr);

    // File persistence. LoadFromFile is NOT an error when the file does not exist: it returns
    // true with defaults. A missing/corrupt file never prevents the app from starting.
    bool SaveToFile(const std::wstring& path, std::wstring* error = nullptr) const;
    static bool LoadFromFile(const std::wstring& path, Settings& out, std::wstring* error = nullptr);
    bool Save(std::wstring* error = nullptr) const;
    static bool Load(Settings& out, std::wstring* error = nullptr);
    // Moves an unparseable settings file aside (settings.json -> settings.json.bad[.N]) so the
    // next successful save cannot silently overwrite the user's original content.
    static bool BackupCorruptFile(const std::wstring& path);

    static std::string ConflictPolicyToName(ConflictPolicy policy);
    static ConflictPolicy ConflictPolicyFromName(const std::string& name, bool* recognized = nullptr);
    static bool IsValidConflictPolicy(ConflictPolicy policy);
};

} // namespace supercopy
