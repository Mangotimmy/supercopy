#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <string>
#include <cstdint>
#include <functional>
#include <thread>
#include <algorithm>

namespace supercopy {

enum class JobKind {
    Copy,
    Move
};

enum class ItemState {
    Pending,
    Queued,
    Copying,
    Paused,
    Done,
    Failed,
    Skipped,
    Cancelled
};

enum class ConflictPolicy {
    Overwrite,
    Skip,
    Rename,
    Ask
};

enum class ConflictResolution {
    Overwrite,
    Skip,
    Rename,
    Cancel
};

struct JobItem {
    uint64_t id = 0;
    std::wstring source;
    std::wstring destination;
    uint64_t size = 0;
    JobKind kind = JobKind::Copy;
    ItemState state = ItemState::Pending;
    uint64_t bytesTransferred = 0;
    DWORD errorCode = 0;
    std::wstring errorMessage;
    bool isDirectory = false;
};

struct CopyOptions {
    int workers = 0;              // 0 means auto-detect hardware_concurrency() clamped 1..32
    size_t bufferBytes = 1024 * 1024;    // default 1 MiB (clamped 256 KiB .. 16 MiB)
    size_t smallFileBytes = 256 * 1024;  // default 256 KiB
    ConflictPolicy conflict = ConflictPolicy::Ask;
    bool verify = false;
    int retryCount = 3;
    uint32_t retryDelayMs = 500;
    bool preserveAcl = false;
    bool preserveOwner = false;
    bool preserveTimestamps = true;
    bool preserveAttributes = true;

    int GetEffectiveWorkers() const {
        int w = workers;
        if (w <= 0) {
            unsigned int hw = std::thread::hardware_concurrency();
            w = (hw > 0) ? static_cast<int>(hw) : 4;
        }
        return std::clamp(w, 1, 32);
    }

    size_t GetEffectiveBufferBytes() const {
        return std::clamp(bufferBytes, static_cast<size_t>(256 * 1024), static_cast<size_t>(16 * 1024 * 1024));
    }
};

struct CopyProgress {
    uint64_t totalFiles = 0;
    uint64_t completedFiles = 0;
    uint64_t failedFiles = 0;
    uint64_t skippedFiles = 0;
    uint64_t totalBytes = 0;
    uint64_t completedBytes = 0;
    double currentSpeedBps = 0.0;
    double etaSeconds = -1.0;
    uint64_t currentFileId = 0;
    std::wstring currentFileName;
    uint64_t currentFileBytes = 0;
    uint64_t currentFileSize = 0;
};

using ProgressCallback = std::function<void(const CopyProgress& progress)>;
using ItemStatusCallback = std::function<void(const JobItem& item)>;
using ConflictCallback = std::function<ConflictResolution(const JobItem& item, const std::wstring& existingDest)>;

} // namespace supercopy
