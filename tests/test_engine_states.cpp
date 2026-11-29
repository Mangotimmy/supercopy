#include "catch.hpp"
#include "core/CopyEngine.h"
#include "core/MetadataHandler.h"
#include "core/PathUtils.h"
#include "test_temp_dir.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

using namespace supercopy;

// Test-only peer for the few private seams used by the hardening regression tests (P2-33/36/38).
namespace supercopy {
struct CopyEngineTestPeer {
    static void SetWorkerCreationFailureAfter(int after) {
        CopyEngine::s_testFailWorkerCreationAfter.store(after, std::memory_order_relaxed);
    }
    static bool RemovePartialDestination(CopyEngine& engine, const std::wstring& dstExt) {
        return engine.RemovePartialDestination(dstExt);
    }
    static bool VerifyCopiedFile(CopyEngine& engine, JobItem& item, const std::wstring& srcPath,
                                 const std::wstring& dstPath) {
        return engine.VerifyCopiedFile(item, srcPath, dstPath);
    }
    static void PushPendingDirectoryMove(CopyEngine& engine, const JobItem& item) {
        engine.m_pendingDirectoryMoves.push_back(item);
    }
    static void FinalizeDirectoryMoves(CopyEngine& engine) {
        engine.FinalizeDirectoryMoves();
    }
    static void SetCompletionPending(CopyEngine& engine, int value) {
        engine.m_completionPending.store(value, std::memory_order_relaxed);
    }
};
} // namespace supercopy

// RAII scope so an injected worker-creation failure can never leak into another test.
struct WorkerCreationFailureScope {
    explicit WorkerCreationFailureScope(int failAfter) {
        CopyEngineTestPeer::SetWorkerCreationFailureAfter(failAfter);
    }
    ~WorkerCreationFailureScope() {
        CopyEngineTestPeer::SetWorkerCreationFailureAfter(-1);
    }
    WorkerCreationFailureScope(const WorkerCreationFailureScope&) = delete;
    WorkerCreationFailureScope& operator=(const WorkerCreationFailureScope&) = delete;
};

// ---------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------

static void CreateFileWithPattern(const std::wstring& path, size_t sizeBytes) {
    HANDLE h = CreateFileW(
        PathUtils::ToExtendedPath(path).c_str(),
        GENERIC_WRITE,
        0,
        nullptr,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        nullptr
    );
    REQUIRE(h != INVALID_HANDLE_VALUE);

    std::vector<uint8_t> chunk(64 * 1024);
    for (size_t i = 0; i < chunk.size(); ++i) {
        chunk[i] = static_cast<uint8_t>(i % 256);
    }

    size_t writtenTotal = 0;
    while (writtenTotal < sizeBytes) {
        DWORD toWrite = static_cast<DWORD>(std::min(chunk.size(), sizeBytes - writtenTotal));
        DWORD written = 0;
        REQUIRE(WriteFile(h, chunk.data(), toWrite, &written, nullptr));
        writtenTotal += written;
    }
    CloseHandle(h);
}

static bool CompareFileContents(const std::wstring& path1, const std::wstring& path2) {
    ScopedHandle h1(CreateFileW(
        PathUtils::ToExtendedPath(path1).c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr,
        OPEN_EXISTING, FILE_FLAG_SEQUENTIAL_SCAN, nullptr));
    ScopedHandle h2(CreateFileW(
        PathUtils::ToExtendedPath(path2).c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr,
        OPEN_EXISTING, FILE_FLAG_SEQUENTIAL_SCAN, nullptr));
    if (!h1.IsValid() || !h2.IsValid()) {
        return false;
    }

    LARGE_INTEGER sz1{}, sz2{};
    GetFileSizeEx(h1.Get(), &sz1);
    GetFileSizeEx(h2.Get(), &sz2);
    if (sz1.QuadPart != sz2.QuadPart) {
        return false;
    }

    std::vector<uint8_t> buf1(64 * 1024);
    std::vector<uint8_t> buf2(64 * 1024);
    DWORD r1 = 0, r2 = 0;
    while (ReadFile(h1.Get(), buf1.data(), static_cast<DWORD>(buf1.size()), &r1, nullptr) && r1 > 0) {
        if (!ReadFile(h2.Get(), buf2.data(), static_cast<DWORD>(buf2.size()), &r2, nullptr) || r1 != r2) {
            return false;
        }
        if (memcmp(buf1.data(), buf2.data(), r1) != 0) {
            return false;
        }
    }
    return true;
}

static void CreateFileWithPatternSeeded(const std::wstring& path, size_t sizeBytes, uint8_t seed) {
    HANDLE h = CreateFileW(
        PathUtils::ToExtendedPath(path).c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL, nullptr);
    REQUIRE(h != INVALID_HANDLE_VALUE);

    std::vector<uint8_t> chunk(64 * 1024);
    for (size_t i = 0; i < chunk.size(); ++i) {
        chunk[i] = static_cast<uint8_t>((i + seed) % 256);
    }

    size_t writtenTotal = 0;
    while (writtenTotal < sizeBytes) {
        DWORD toWrite = static_cast<DWORD>(std::min(chunk.size(), sizeBytes - writtenTotal));
        DWORD written = 0;
        REQUIRE(WriteFile(h, chunk.data(), toWrite, &written, nullptr));
        writtenTotal += written;
    }
    CloseHandle(h);
}

// Returns the names (not paths) of leftover staging files in a directory.
static std::vector<std::wstring> ListStagingFiles(const std::wstring& dir) {
    std::vector<std::wstring> staging;
    const std::wstring pattern =
        PathUtils::CombinePath(PathUtils::ToExtendedPath(dir), L"*");
    WIN32_FIND_DATAW findData{};
    HANDLE findHandle = FindFirstFileW(pattern.c_str(), &findData);
    if (findHandle != INVALID_HANDLE_VALUE) {
        do {
            const std::wstring name = findData.cFileName;
            if (name.find(L".supercopy_tmp_") != std::wstring::npos) {
                staging.push_back(name);
            }
        } while (FindNextFileW(findHandle, &findData));
        FindClose(findHandle);
    }
    return staging;
}

static JobItem MakeFileItem(uint64_t id, const std::wstring& src, const std::wstring& dst,
                            uint64_t size, JobKind kind = JobKind::Copy) {
    JobItem item;
    item.id = id;
    item.source = src;
    item.destination = dst;
    item.size = size;
    item.kind = kind;
    item.state = ItemState::Pending;
    return item;
}

static JobItem MakeDirectoryItem(uint64_t id, const std::wstring& src, const std::wstring& dst,
                                 JobKind kind = JobKind::Copy) {
    JobItem item = MakeFileItem(id, src, dst, 0, kind);
    item.isDirectory = true;
    return item;
}

static CopyOptions StreamingOptions() {
    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 64 * 1024;
    options.smallFileBytes = 0; // always exercise the streaming loop
    return options;
}

static std::string Narrow(const std::wstring& text) {
    std::string result;
    result.reserve(text.size());
    for (wchar_t character : text) {
        // State names are ASCII; explicit cast avoids an implicit wchar_t -> char truncation.
        result.push_back(static_cast<char>(character));
    }
    return result;
}

// Records everything the engine reports, thread-safely: progress/state callbacks may run on
// worker threads, and several workers may report at the same time.
class TraceRecorder {
public:
    void OnState(EngineState from, EngineState to) {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_transitions.emplace_back(from, to);
    }

    void OnItem(const JobItem& item) {
        {
            std::lock_guard<std::mutex> lock(m_mutex);
            m_itemStates.push_back(item.state);
            m_itemStatesById[item.id].push_back(item.state);
        }
        m_itemStateCv.notify_all();
    }

    // Barrier: waits until the item-status callback reported `state` (no polling/sleeps).
    bool WaitForItemState(ItemState state, std::chrono::milliseconds timeout) {
        std::unique_lock<std::mutex> lock(m_mutex);
        return m_itemStateCv.wait_for(lock, timeout, [this, state]() {
            return std::find(m_itemStates.begin(), m_itemStates.end(), state) !=
                   m_itemStates.end();
        });
    }

    std::vector<std::pair<EngineState, EngineState>> Transitions() {
        std::lock_guard<std::mutex> lock(m_mutex);
        return m_transitions;
    }

    std::vector<ItemState> ItemStates() {
        std::lock_guard<std::mutex> lock(m_mutex);
        return m_itemStates;
    }

    std::map<uint64_t, std::vector<ItemState>> ItemStatesById() {
        std::lock_guard<std::mutex> lock(m_mutex);
        return m_itemStatesById;
    }

private:
    std::mutex m_mutex;
    std::condition_variable m_itemStateCv;
    std::vector<std::pair<EngineState, EngineState>> m_transitions;
    std::vector<ItemState> m_itemStates;
    std::map<uint64_t, std::vector<ItemState>> m_itemStatesById;
};

// Deterministic pause barrier (P2-32): Pause() is requested by the WORKER from its progress
// callback as soon as the first chunk has actually been transferred. Applying the pause on the
// worker thread means no main-thread scheduling delay (loaded CI machine) can ever let the copy
// finish before the pause lands, and no sequencing sleep is needed. Wait() blocks on a
// condition variable signalled after Pause() returned.
class WorkerPauseBarrier {
public:
    explicit WorkerPauseBarrier(CopyEngine& engine) : m_engine(engine) {
        m_engine.SetProgressCallback([this](const CopyProgress& progress) {
            if (progress.completedBytes > 0 && !m_requested.exchange(true)) {
                m_engine.Pause();
                {
                    std::lock_guard<std::mutex> lock(m_mutex);
                    m_signaled = true;
                }
                m_cv.notify_all();
            }
        });
    }

    bool Wait(std::chrono::milliseconds timeout) {
        std::unique_lock<std::mutex> lock(m_mutex);
        return m_cv.wait_for(lock, timeout, [this]() { return m_signaled; });
    }

    WorkerPauseBarrier(const WorkerPauseBarrier&) = delete;
    WorkerPauseBarrier& operator=(const WorkerPauseBarrier&) = delete;

private:
    CopyEngine& m_engine;
    std::atomic<bool> m_requested{ false };
    std::mutex m_mutex;
    std::condition_variable m_cv;
    bool m_signaled = false;
};

static void RequireStateTrace(
    const std::vector<std::pair<EngineState, EngineState>>& actual,
    const std::vector<std::pair<EngineState, EngineState>>& expected
) {
    REQUIRE(actual.size() == expected.size());
    const size_t count = std::min(actual.size(), expected.size());
    for (size_t i = 0; i < count; ++i) {
        const std::wstring actualText = std::wstring(StateMachineHarness::StateToString(actual[i].first)) +
                                        L"->" + StateMachineHarness::StateToString(actual[i].second);
        const std::wstring expectedText = std::wstring(StateMachineHarness::StateToString(expected[i].first)) +
                                          L"->" + StateMachineHarness::StateToString(expected[i].second);
        INFO("transition index " << i << ": actual=" << Narrow(actualText)
                                 << " expected=" << Narrow(expectedText));
        REQUIRE(actual[i].first == expected[i].first);
        REQUIRE(actual[i].second == expected[i].second);
    }
}

static void RequireItemTrace(const std::vector<ItemState>& actual, const std::vector<ItemState>& expected) {
    REQUIRE(actual.size() == expected.size());
    const size_t count = std::min(actual.size(), expected.size());
    for (size_t i = 0; i < count; ++i) {
        INFO("item status index " << i);
        REQUIRE(actual[i] == expected[i]);
    }
}

// Cancels are only deterministic once data is actually moving; wait for the first chunk.
// The 1 ms poll is a load-bearing backoff for observing atomics, not sequencing between
// threads (all sequencing in these tests uses events/condition variables).
static void WaitForSomeProgress(CopyEngine& engine, int timeoutMs = 5000) {
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
    while (engine.GetProgress().completedBytes == 0 &&
           engine.IsRunning() &&
           std::chrono::steady_clock::now() < deadline) {
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
}

// ---------------------------------------------------------------------------------------
// State-machine traces: exact sequences recorded through SetStateChangeCallback
// ---------------------------------------------------------------------------------------

TEST_CASE("Engine State Trace - Normal Copy", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_normal");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"normal_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"normal_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });

    REQUIRE(engine.Start({ MakeFileItem(1, src, dst, size) }, StreamingOptions()));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::Completed }
    });
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("Engine State Trace - Cancel Mid-Copy", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_cancel");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"cancel_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"cancel_dst.bin");
    const size_t size = 32 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyOptions options = StreamingOptions();
    options.bufferBytes = 32 * 1024;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });

    REQUIRE(engine.Start({ MakeFileItem(2, src, dst, size) }, options));
    WaitForSomeProgress(engine);
    engine.Cancel();
    engine.Wait();

    REQUIRE(engine.IsCancelled());
    REQUIRE(engine.GetState() == EngineState::Cancelled);
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::Cancelled }
    });
    REQUIRE_FALSE(PathUtils::FileExists(dst));
    // Bytes written into the deleted partial file are not completed progress (P2-7).
    REQUIRE(engine.GetProgress().completedBytes == 0);
}

TEST_CASE("Engine State Trace - Failed Source", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_failed");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"failed_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"failed_dst.bin");
    CreateFileWithPattern(src, 4096);

    ScopedHandle locked(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(),
        GENERIC_READ,
        0, // exclusive: no sharing at all
        nullptr,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        nullptr));
    REQUIRE(locked.IsValid());

    CopyOptions options = StreamingOptions();
    options.retryCount = 0;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });

    REQUIRE(engine.Start({ MakeFileItem(3, src, dst, 4096) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Failed);
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::Failed }
    });
}

TEST_CASE("Engine State Trace - Conflict Skip", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_skip");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"skip_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"skip_dst.bin");
    CreateFileWithPattern(src, 64 * 1024);
    CreateFileWithPattern(dst, 1024); // pre-existing destination => conflict

    CopyOptions options = StreamingOptions();
    options.conflict = ConflictPolicy::Skip;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });
    // A registered conflict callback makes the engine visibly enter ConflictWait.
    engine.SetConflictCallback([](const JobItem& /*item*/, const std::wstring& /*dest*/) {
        return ConflictResolution::Skip;
    });

    REQUIRE(engine.Start({ MakeFileItem(4, src, dst, 64 * 1024) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(engine.GetProgress().skippedFiles == 1);
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::ConflictWait },
        { EngineState::ConflictWait, EngineState::Copying },
        { EngineState::Copying, EngineState::Completed }
    });
}

TEST_CASE("Engine State Trace - Conflict Rename", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_rename");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"rename_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"rename_dst.bin");
    const std::wstring renamed = PathUtils::CombinePath(dir, L"rename_dst (1).bin");
    CreateFileWithPattern(src, 64 * 1024);
    CreateFileWithPattern(dst, 1024); // pre-existing destination => conflict

    CopyOptions options = StreamingOptions();
    options.conflict = ConflictPolicy::Ask;

    std::atomic<bool> callbackCalled{ false };
    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });
    engine.SetConflictCallback([&callbackCalled](const JobItem& /*item*/, const std::wstring& /*dest*/) {
        callbackCalled.store(true);
        return ConflictResolution::Rename;
    });

    REQUIRE(engine.Start({ MakeFileItem(5, src, dst, 64 * 1024) }, options));
    engine.Wait();

    REQUIRE(callbackCalled.load());
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(engine.GetProgress().completedFiles == 1);
    REQUIRE(PathUtils::FileExists(renamed));
    REQUIRE(CompareFileContents(src, renamed));
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::ConflictWait },
        { EngineState::ConflictWait, EngineState::Copying },
        { EngineState::Copying, EngineState::Completed }
    });
}

TEST_CASE("Engine State Trace - Pause and Resume", "[CopyEngine][StateTrace]") {
    supercopy_test::TempDir tempDir(L"trace_pause");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"pause_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"pause_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetStateChangeCallback([&recorder](EngineState from, EngineState to) {
        recorder.OnState(from, to);
    });
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });
    // Barrier instead of a sleep: the worker pauses itself after the first transferred chunk.
    WorkerPauseBarrier pauseBarrier(engine);

    REQUIRE(engine.Start({ MakeFileItem(6, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    REQUIRE(recorder.WaitForItemState(ItemState::Paused, std::chrono::seconds(5)));
    engine.Resume();
    REQUIRE_FALSE(engine.IsPaused());
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    RequireStateTrace(recorder.Transitions(), {
        { EngineState::Idle, EngineState::Queued },
        { EngineState::Queued, EngineState::Copying },
        { EngineState::Copying, EngineState::Paused },
        { EngineState::Paused, EngineState::Copying },
        { EngineState::Copying, EngineState::Completed }
    });
    REQUIRE(CompareFileContents(src, dst));
}

// ---------------------------------------------------------------------------------------
// Item-level states observed through the ItemStatusCallback (DESIGN 14)
// ---------------------------------------------------------------------------------------

TEST_CASE("Item Status Trace - Queued/Copying/Done", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_done");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"item_done_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"item_done_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    JobItem item = MakeFileItem(10, src, dst, size);
    REQUIRE(item.state == ItemState::Pending);

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    REQUIRE(engine.Start({ item }, StreamingOptions()));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    RequireItemTrace(recorder.ItemStates(), {
        ItemState::Queued, ItemState::Copying, ItemState::Done
    });
}

TEST_CASE("Item Status Trace - Queued/Copying/Skipped", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_skip");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"item_skip_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"item_skip_dst.bin");
    CreateFileWithPattern(src, 64 * 1024);
    CreateFileWithPattern(dst, 1024);

    CopyOptions options = StreamingOptions();
    options.conflict = ConflictPolicy::Skip;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    REQUIRE(engine.Start({ MakeFileItem(11, src, dst, 64 * 1024) }, options));
    engine.Wait();

    RequireItemTrace(recorder.ItemStates(), {
        ItemState::Queued, ItemState::Copying, ItemState::Skipped
    });
}

TEST_CASE("Item Status Trace - Queued/Copying/Failed", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_failed");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"item_failed_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"item_failed_dst.bin");
    CreateFileWithPattern(src, 4096);

    ScopedHandle locked(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(), GENERIC_READ, 0, nullptr, OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(locked.IsValid());

    CopyOptions options = StreamingOptions();
    options.retryCount = 0;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    REQUIRE(engine.Start({ MakeFileItem(12, src, dst, 4096) }, options));
    engine.Wait();

    RequireItemTrace(recorder.ItemStates(), {
        ItemState::Queued, ItemState::Copying, ItemState::Failed
    });
}

TEST_CASE("Item Status Trace - Queued/Copying/Cancelled", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_cancel");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"item_cancel_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"item_cancel_dst.bin");
    const size_t size = 32 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyOptions options = StreamingOptions();
    options.bufferBytes = 32 * 1024;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    REQUIRE(engine.Start({ MakeFileItem(13, src, dst, size) }, options));
    WaitForSomeProgress(engine);
    engine.Cancel();
    engine.Wait();

    RequireItemTrace(recorder.ItemStates(), {
        ItemState::Queued, ItemState::Copying, ItemState::Cancelled
    });
}

TEST_CASE("Item Status Trace - Paused and resumed item", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_paused");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"item_paused_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"item_paused_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });
    // Same deterministic worker-side pause barrier as the state trace (P2-32).
    WorkerPauseBarrier pauseBarrier(engine);

    REQUIRE(engine.Start({ MakeFileItem(14, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    REQUIRE(recorder.WaitForItemState(ItemState::Paused, std::chrono::seconds(5)));
    engine.Resume();
    REQUIRE_FALSE(engine.IsPaused());
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    RequireItemTrace(recorder.ItemStates(), {
        ItemState::Queued, ItemState::Copying, ItemState::Paused, ItemState::Copying, ItemState::Done
    });
}

TEST_CASE("Item Status - queued items get a terminal Cancelled status", "[CopyEngine][ItemStatus]") {
    supercopy_test::TempDir tempDir(L"item_drop");
    const std::wstring& dir = tempDir.Path();

    const size_t size = 1024 * 1024;
    std::vector<JobItem> items;
    for (int index = 0; index < 3; ++index) {
        const std::wstring src = PathUtils::CombinePath(
            dir, L"drop_" + std::to_wstring(index) + L"_src.bin");
        const std::wstring dst = PathUtils::CombinePath(
            dir, L"drop_" + std::to_wstring(index) + L"_dst.bin");
        CreateFileWithPattern(src, size);
        items.push_back(MakeFileItem(static_cast<uint64_t>(200 + index), src, dst, size));
    }

    CopyOptions options = StreamingOptions();
    options.workers = 1;
    options.bufferBytes = 32 * 1024;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    // Deterministically pause the worker mid-item (worker-side barrier), then cancel: the
    // items still queued must get a terminal Cancelled status instead of being dropped
    // silently (P2-7).
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start(items, options));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    REQUIRE(recorder.WaitForItemState(ItemState::Paused, std::chrono::seconds(5)));
    engine.Cancel();
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Cancelled);
    const std::map<uint64_t, std::vector<ItemState>> byId = recorder.ItemStatesById();
    REQUIRE(byId.size() == 3);
    for (const auto& entry : byId) {
        REQUIRE_FALSE(entry.second.empty());
        INFO("item id " << entry.first);
        REQUIRE(entry.second.back() == ItemState::Cancelled);
    }
}

// ---------------------------------------------------------------------------------------
// Bounded WaitFor (P1-5) and queue reuse
// ---------------------------------------------------------------------------------------

TEST_CASE("WaitFor returns true when the run finishes", "[CopyEngine][WaitFor]") {
    supercopy_test::TempDir tempDir(L"waitfor_ok");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"waitfor_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"waitfor_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(20, src, dst, size) }, StreamingOptions()));
    REQUIRE(engine.WaitFor(std::chrono::seconds(30)));
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));

    // Idempotent after completion.
    REQUIRE(engine.WaitFor(std::chrono::milliseconds(0)));
}

TEST_CASE("WaitFor times out while paused and Cancel unblocks it", "[CopyEngine][WaitFor]") {
    supercopy_test::TempDir tempDir(L"waitfor_pause");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"waitfor_pause_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"waitfor_pause_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start({ MakeFileItem(21, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());

    REQUIRE_FALSE(engine.WaitFor(std::chrono::milliseconds(50)));

    engine.Cancel();
    REQUIRE(engine.WaitFor(std::chrono::seconds(10)));
    REQUIRE(engine.GetState() == EngineState::Cancelled);
}

// ---------------------------------------------------------------------------------------
// P1 regression tests
// ---------------------------------------------------------------------------------------

TEST_CASE("P1-1 small-file failure preserves a pre-existing destination", "[CopyEngine][Regression]") {
    supercopy_test::TempDir tempDir(L"p1_1");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p1_1_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p1_1_dst.bin");
    const std::wstring reference = PathUtils::CombinePath(dir, L"p1_1_reference.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 8192);     // the user's existing destination
    CreateFileWithPattern(reference, 8192); // identical bytes, for comparison

    // Lock the source exclusively so CopyFileEx fails before touching the destination.
    ScopedHandle locked(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(), GENERIC_READ, 0, nullptr, OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(locked.IsValid());

    CopyOptions options;
    options.workers = 1;
    options.smallFileBytes = 1024 * 1024; // force the CopyFileEx fast path
    options.conflict = ConflictPolicy::Overwrite; // destination exists on purpose
    options.retryCount = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(30, src, dst, 4096) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 8192);
    REQUIRE(CompareFileContents(dst, reference));
    // No staging file may survive the failure.
    REQUIRE_FALSE(PathUtils::FileExists(dst + L".supercopy_tmp_30"));
}

TEST_CASE("P1-2 Move reports failure when the source cannot be deleted", "[CopyEngine][Regression]") {
    supercopy_test::TempDir tempDir(L"p1_2");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p1_2_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p1_2_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    // Hold the source open without FILE_SHARE_DELETE: the same-volume rename and the final
    // DeleteFileW both fail, while the streaming read (FILE_SHARE_READ) still succeeds.
    ScopedHandle sharedRead(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(sharedRead.IsValid());

    CopyOptions options = StreamingOptions();
    options.retryCount = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(31, src, dst, size, JobKind::Move) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE(PathUtils::FileExists(src));
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == size);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("P1-3 directory Move uses a same-volume rename for a leaf directory", "[CopyEngine][Regression]") {
    supercopy_test::TempDir tempDir(L"p1_3a");
    const std::wstring& dir = tempDir.Path();
    const std::wstring srcDir = PathUtils::CombinePath(dir, L"leaf_src_dir");
    const std::wstring dstDir = PathUtils::CombinePath(dir, L"leaf_dst_dir");
    REQUIRE(PathUtils::EnsureDirectoryExists(srcDir));

    CopyOptions options;
    options.workers = 1;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeDirectoryItem(32, srcDir, dstDir, JobKind::Move) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE_FALSE(PathUtils::DirectoryExists(srcDir));
    REQUIRE(PathUtils::DirectoryExists(dstDir));
}

TEST_CASE("P1-3 directory tree Move removes the source tree after its children", "[CopyEngine][Regression]") {
    supercopy_test::TempDir tempDir(L"p1_3b");
    const std::wstring& dir = tempDir.Path();
    const std::wstring srcDir = PathUtils::CombinePath(dir, L"tree_src_dir");
    const std::wstring dstDir = PathUtils::CombinePath(dir, L"tree_dst_dir");
    REQUIRE(PathUtils::EnsureDirectoryExists(srcDir));
    const std::wstring srcFile = PathUtils::CombinePath(srcDir, L"payload.bin");
    const std::wstring dstFile = PathUtils::CombinePath(dstDir, L"payload.bin");
    const std::wstring reference = PathUtils::CombinePath(dir, L"tree_reference.bin");
    const size_t size = 256 * 1024;
    CreateFileWithPattern(srcFile, size);
    CreateFileWithPattern(reference, size);

    CopyOptions options;
    options.workers = 1;

    CopyEngine engine;
    REQUIRE(engine.Start({
        MakeDirectoryItem(40, srcDir, dstDir, JobKind::Move),
        MakeFileItem(41, srcFile, dstFile, size, JobKind::Move)
    }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE_FALSE(PathUtils::DirectoryExists(srcDir));
    REQUIRE(PathUtils::DirectoryExists(dstDir));
    REQUIRE(PathUtils::FileExists(dstFile));
    REQUIRE(PathUtils::GetFileSize(dstFile) == size);
    REQUIRE(CompareFileContents(dstFile, reference));
}

// ---------------------------------------------------------------------------------------
// Second-pass nit regressions (P2-22 .. P2-29)
// ---------------------------------------------------------------------------------------

TEST_CASE("P2-22 cancel during a paused wait is Cancelled, never Failed", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_22_pause");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_22_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_22_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    TraceRecorder recorder;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start({ MakeFileItem(70, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    // Barrier: the worker has actually reported Paused (so Cancel hits a paused wait).
    REQUIRE(recorder.WaitForItemState(ItemState::Paused, std::chrono::seconds(5)));
    engine.Cancel();
    engine.Wait();

    REQUIRE(engine.IsCancelled());
    REQUIRE(engine.GetState() == EngineState::Cancelled);
    REQUIRE(engine.GetProgress().failedFiles == 0);
    REQUIRE(engine.GetProgress().completedFiles == 0);
    REQUIRE_FALSE(PathUtils::FileExists(dst));
    REQUIRE(ListStagingFiles(dir).empty());
}

TEST_CASE("P2-23 repeated Cancel keeps sweeping while waiting", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_23_waitfor");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_23_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_23_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start({ MakeFileItem(71, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());

    // Repeat the sweep (Cancel() must not early-return before aborting in-flight I/O) and use
    // the bounded wait: the sweep loop in WaitFor() must observe the worker stopping (P2-23).
    engine.Cancel();
    engine.Cancel();
    REQUIRE(engine.WaitFor(std::chrono::seconds(10)));
    REQUIRE(engine.GetState() == EngineState::Cancelled);
    REQUIRE(engine.GetProgress().failedFiles == 0);
    REQUIRE_FALSE(PathUtils::FileExists(dst));
}

TEST_CASE("P2-23 blocking Wait after cancel returns once workers stop", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_23_wait");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_23_wait_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_23_wait_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start({ MakeFileItem(72, src, dst, size) }, StreamingOptions()));
    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    engine.Cancel();
    engine.Wait(); // must return; no unbounded join against the paused worker

    REQUIRE(engine.GetState() == EngineState::Cancelled);
    REQUIRE_FALSE(PathUtils::FileExists(dst));
}

TEST_CASE("P2-24 parallel copies to one destination use unique staging names", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_24_staging");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src1 = PathUtils::CombinePath(dir, L"p2_24_src1.bin");
    const std::wstring src2 = PathUtils::CombinePath(dir, L"p2_24_src2.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_24_dst.bin");
    const size_t size = 8 * 1024 * 1024;
    CreateFileWithPatternSeeded(src1, size, 1);
    CreateFileWithPatternSeeded(src2, size, 2);

    CopyOptions options;
    options.workers = 1;
    options.smallFileBytes = 16 * 1024 * 1024; // force the staging (CopyFileEx) path
    options.conflict = ConflictPolicy::Overwrite;
    options.retryCount = 0;

    CopyEngine engine1;
    CopyEngine engine2;
    std::atomic<bool> go{ false };
    const auto run = [&go, &options, &dst, size](CopyEngine& engine, const std::wstring& src) {
        while (!go.load(std::memory_order_acquire)) {
            std::this_thread::yield();
        }
        engine.Start({ MakeFileItem(1, src, dst, size) }, options);
        engine.Wait();
    };

    std::thread thread1(run, std::ref(engine1), std::cref(src1));
    std::thread thread2(run, std::ref(engine2), std::cref(src2));
    go.store(true, std::memory_order_release);
    thread1.join();
    thread2.join();

    // With a predictable staging name both copies would collide on the same staging file and
    // one of them would spuriously fail; unique names let both complete (P2-24).
    REQUIRE(engine1.GetState() == EngineState::Completed);
    REQUIRE(engine2.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == size);
    REQUIRE((CompareFileContents(dst, src1) || CompareFileContents(dst, src2)));
    REQUIRE(ListStagingFiles(dir).empty());
}

TEST_CASE("P2-25 replace falls back to direct overwrite when delete sharing is denied", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_25_replace");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_25_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_25_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);
    CreateFileWithPattern(dst, 1024);

    // Another "process" holds the destination open for read+write but without
    // FILE_SHARE_DELETE: a rename-based replace must fail, a direct overwrite can succeed.
    ScopedHandle openDestination(CreateFileW(
        PathUtils::ToExtendedPath(dst).c_str(),
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        nullptr));
    REQUIRE(openDestination.IsValid());

    CopyOptions options;
    options.workers = 1;
    options.smallFileBytes = 4 * 1024 * 1024;
    options.conflict = ConflictPolicy::Overwrite;
    options.retryCount = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(73, src, dst, size) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    // Release the competing handle before reading the destination back (it does not share
    // write access, which would make the verification open itself fail).
    openDestination.Reset();
    REQUIRE(PathUtils::GetFileSize(dst) == size);
    REQUIRE(CompareFileContents(src, dst));
    REQUIRE(ListStagingFiles(dir).empty());
}

TEST_CASE("P2-26 failed small-file copy keeps the destination read-only bit", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_26_readonly");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_26_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_26_dst.bin");
    const std::wstring reference = PathUtils::CombinePath(dir, L"p2_26_reference.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 8192);
    CreateFileWithPattern(reference, 8192);
    REQUIRE(MetadataHandler::SetAttributes(dst, FILE_ATTRIBUTE_READONLY));
    REQUIRE((MetadataHandler::GetAttributes(dst) & FILE_ATTRIBUTE_READONLY) != 0);

    // Lock the source exclusively so the staging copy fails before touching the destination.
    ScopedHandle locked(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(), GENERIC_READ, 0, nullptr, OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(locked.IsValid());

    CopyOptions options;
    options.workers = 1;
    options.smallFileBytes = 1024 * 1024;
    options.conflict = ConflictPolicy::Overwrite;
    options.retryCount = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(74, src, dst, 4096) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 8192);
    REQUIRE(CompareFileContents(dst, reference));
    // The failed attempt must not have cleared the old destination's read-only bit (P2-26).
    REQUIRE((MetadataHandler::GetAttributes(dst) & FILE_ATTRIBUTE_READONLY) != 0);
    REQUIRE(ListStagingFiles(dir).empty());

    MetadataHandler::SetAttributes(dst, FILE_ATTRIBUTE_NORMAL);
}

TEST_CASE("P2-27/P2-28 partial directory Move neither deletes nor claims the source", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_27_partial");
    const std::wstring& dir = tempDir.Path();
    const std::wstring srcDir = PathUtils::CombinePath(dir, L"p2_27_src_dir");
    const std::wstring dstDir = PathUtils::CombinePath(dir, L"p2_27_dst_dir");
    REQUIRE(PathUtils::EnsureDirectoryExists(srcDir));
    const std::wstring leftover = PathUtils::CombinePath(srcDir, L"leftover.bin");
    CreateFileWithPattern(leftover, 64 * 1024); // NOT part of the job item list

    CopyOptions options;
    options.workers = 1;

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    REQUIRE(engine.Start({ MakeDirectoryItem(80, srcDir, dstDir, JobKind::Move) }, options));
    engine.Wait();

    // The directory is not empty on disk, so the rename fast path must not run; the copy path
    // creates the destination but cannot remove the source directory, which must be reported
    // as Failed instead of a silent Done (P2-27 partial list, P2-28 removal failure).
    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE(engine.GetProgress().failedFiles == 1);
    REQUIRE(engine.GetProgress().completedFiles == 0);
    REQUIRE(PathUtils::DirectoryExists(srcDir));
    REQUIRE(PathUtils::FileExists(leftover));
    REQUIRE(PathUtils::DirectoryExists(dstDir));

    const std::vector<ItemState> itemStates = recorder.ItemStates();
    REQUIRE_FALSE(itemStates.empty());
    REQUIRE(itemStates.back() == ItemState::Failed);
}

TEST_CASE("P2-29 Wait from a worker item-status callback is a no-op and the run completes", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_29_reentrant");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_29_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_29_dst.bin");
    const size_t size = 4 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    std::atomic<bool> callbackWaitCalled{ false };
    engine.SetItemStatusCallback([&engine, &callbackWaitCalled](const JobItem& reported) {
        if (reported.state == ItemState::Copying &&
            !callbackWaitCalled.exchange(true, std::memory_order_acq_rel)) {
            // Called on a worker thread: must return immediately instead of self-joining and
            // must not commit the terminal state from inside the callback (P2-29).
            engine.Wait();
        }
    });

    REQUIRE(engine.Start({ MakeFileItem(81, src, dst, size) }, StreamingOptions()));
    engine.Wait();

    REQUIRE(callbackWaitCalled.load());
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(CompareFileContents(src, dst));
}

// ---------------------------------------------------------------------------------------
// Third-pass nit regressions (P2-33, P2-34, P2-36, P2-37, P2-38)
// ---------------------------------------------------------------------------------------

TEST_CASE("P2-33 partial worker creation failure rolls back and keeps the engine usable",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_33_threadfail");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_33_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_33_dst.bin");
    const size_t size = 256 * 1024;
    CreateFileWithPattern(src, size);

    CopyOptions options = StreamingOptions();
    options.workers = 4;

    TraceRecorder itemRecorder;
    TraceRecorder stateRecorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&itemRecorder](const JobItem& reported) {
        itemRecorder.OnItem(reported);
    });
    engine.SetStateChangeCallback([&stateRecorder](EngineState from, EngineState to) {
        stateRecorder.OnState(from, to);
    });
    {
        // Create exactly one worker, then simulate thread-creation failure.
        WorkerCreationFailureScope failureScope(1);
        REQUIRE_FALSE(engine.Start({ MakeFileItem(90, src, dst, size) }, options));
    }
    REQUIRE_FALSE(engine.IsRunning());
    REQUIRE_FALSE(engine.IsCancelled());
    REQUIRE(engine.GetState() == EngineState::Idle);

    // P2-45: Copying is published only once the pool exists, so a failed Start reports
    // Queued -> Idle and never a run that supposedly started.
    for (const auto& transition : stateRecorder.Transitions()) {
        REQUIRE(transition.second != EngineState::Copying);
    }
    REQUIRE_FALSE(stateRecorder.Transitions().empty());

    // P2-39: with the start gate the workers never processed anything, so a failed Start has
    // created no files and must not expose a partial run through GetProgress().
    REQUIRE_FALSE(PathUtils::FileExists(dst));
    const CopyProgress progress = engine.GetProgress();
    REQUIRE(progress.totalFiles == 0);
    REQUIRE(progress.completedFiles == 0);
    REQUIRE(progress.failedFiles == 0);
    REQUIRE(progress.skippedFiles == 0);
    REQUIRE(progress.totalBytes == 0);
    REQUIRE(progress.completedBytes == 0);
    // ...and the unpublished items receive a terminal Cancelled status (not left Queued).
    REQUIRE_FALSE(itemRecorder.ItemStates().empty());
    for (ItemState state : itemRecorder.ItemStates()) {
        REQUIRE(state == ItemState::Cancelled);
    }

    // Old bug (P2-33): the poisoned counter made Cancel()+Wait() spin forever.
    engine.Cancel();
    REQUIRE(engine.WaitFor(std::chrono::seconds(2)));

    // The engine must be reusable afterwards: a full run on the same object succeeds.
    const std::wstring src2 = PathUtils::CombinePath(dir, L"p2_33_src2.bin");
    const std::wstring dst2 = PathUtils::CombinePath(dir, L"p2_33_dst2.bin");
    CreateFileWithPattern(src2, size);
    REQUIRE(engine.Start({ MakeFileItem(91, src2, dst2, size) }, options));
    REQUIRE(engine.WaitFor(std::chrono::seconds(10)));
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(CompareFileContents(src2, dst2));
}

TEST_CASE("P2-33 zero workers created also fails cleanly without a hang",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_33_zero");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_33_zero_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_33_zero_dst.bin");
    CreateFileWithPattern(src, 4096);

    CopyOptions options = StreamingOptions();
    options.workers = 3;

    {
        WorkerCreationFailureScope failureScope(0);
        CopyEngine engine;
        REQUIRE_FALSE(engine.Start({ MakeFileItem(92, src, dst, 4096) }, options));
        REQUIRE_FALSE(engine.IsRunning());
        REQUIRE(engine.WaitFor(std::chrono::seconds(2)));
    }
}

TEST_CASE("P2-34 cancelled finalize classifies a failed removal as Cancelled",
          "[CopyEngine][Regression][Nits]") {
    // Deterministic (peer-driven) coverage of the finalize classification: drive
    // FinalizeDirectoryMoves directly with a pending cancel, so the abort/cancel branch is
    // exercised regardless of how the cancel races the worker (reviewer note on the old test).
    supercopy_test::TempDir tempDir(L"p2_34_finalize");
    const std::wstring& dir = tempDir.Path();
    const std::wstring srcDir = PathUtils::CombinePath(dir, L"p2_34_src_dir");
    const std::wstring dstDir = PathUtils::CombinePath(dir, L"p2_34_dst_dir");
    REQUIRE(PathUtils::EnsureDirectoryExists(srcDir));
    const std::wstring leftover = PathUtils::CombinePath(srcDir, L"leftover.bin");
    CreateFileWithPattern(leftover, 64 * 1024); // makes RemoveDirectoryW fail (not empty)

    TraceRecorder recorder;
    CopyEngine engine;
    engine.SetItemStatusCallback([&recorder](const JobItem& reported) {
        recorder.OnItem(reported);
    });

    JobItem directoryItem = MakeDirectoryItem(93, srcDir, dstDir, JobKind::Move);
    CopyEngineTestPeer::PushPendingDirectoryMove(engine, directoryItem);
    engine.Cancel(); // pending cancel
    CopyEngineTestPeer::FinalizeDirectoryMoves(engine);

    // The source directory survives (it is not empty) but the cancelled run must not report
    // a failure: it is a Cancelled item, and failedFiles stays untouched.
    REQUIRE(engine.GetProgress().failedFiles == 0);
    REQUIRE(PathUtils::DirectoryExists(srcDir));
    REQUIRE(PathUtils::FileExists(leftover));
    const std::vector<ItemState> states = recorder.ItemStates();
    REQUIRE_FALSE(states.empty());
    REQUIRE(states.back() == ItemState::Cancelled);
}

TEST_CASE("P2-36 partial destination removal failures are reported", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_36_cleanup");
    const std::wstring& dir = tempDir.Path();
    const std::wstring path = PathUtils::CombinePath(dir, L"p2_36_partial.bin");
    CreateFileWithPattern(path, 4096);
    const std::wstring ext = PathUtils::ToExtendedPath(path);

    CopyEngine engine;
    REQUIRE(CopyEngineTestPeer::RemovePartialDestination(engine, ext));
    REQUIRE_FALSE(PathUtils::FileExists(path));

    // A partial file held open without FILE_SHARE_DELETE cannot be removed; that must be
    // reported (returns false) instead of being silently ignored (P2-36).
    CreateFileWithPattern(path, 4096);
    ScopedHandle exclusive(CreateFileW(ext.c_str(), GENERIC_READ, 0, nullptr, OPEN_EXISTING,
                                       FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(exclusive.IsValid());
    REQUIRE_FALSE(CopyEngineTestPeer::RemovePartialDestination(engine, ext));
    REQUIRE(PathUtils::FileExists(path));
}

TEST_CASE("P2-37 failed Move restores the destination read-only bit",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_37_moveattrs");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_37_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_37_dst.bin");
    const std::wstring reference = PathUtils::CombinePath(dir, L"p2_37_reference.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 8192);
    CreateFileWithPattern(reference, 8192);
    REQUIRE(MetadataHandler::SetAttributes(dst, FILE_ATTRIBUTE_READONLY));

    // Locked source: both the same-volume rename and the streaming fallback fail.
    ScopedHandle locked(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(), GENERIC_READ, 0, nullptr, OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL, nullptr));
    REQUIRE(locked.IsValid());

    CopyOptions options;
    options.workers = 1;
    options.conflict = ConflictPolicy::Overwrite;
    options.retryCount = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeFileItem(94, src, dst, 4096, JobKind::Move) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 8192);
    REQUIRE(CompareFileContents(dst, reference));
    // The failed Move must not leave the old destination's read-only bit cleared (P2-37).
    REQUIRE((MetadataHandler::GetAttributes(dst) & FILE_ATTRIBUTE_READONLY) != 0);

    MetadataHandler::SetAttributes(dst, FILE_ATTRIBUTE_NORMAL);
}

TEST_CASE("P2-38 checksum mismatch records ERROR_CRC", "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_38_crc");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_38_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_38_dst.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 8192); // different size/content => mismatch

    CopyEngine engine;
    JobItem item = MakeFileItem(95, src, dst, 4096);
    item.state = ItemState::Copying;

    REQUIRE_FALSE(CopyEngineTestPeer::VerifyCopiedFile(engine, item, src, dst));
    REQUIRE(item.state == ItemState::Failed);
    REQUIRE(item.errorCode == ERROR_CRC);
    REQUIRE(engine.GetProgress().failedFiles == 1);
}

TEST_CASE("P2-38 cancelled checksum verification is Cancelled with ABORTED",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_38_cancel");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_38_cancel_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_38_cancel_dst.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 8192);

    CopyEngine engine;
    engine.Cancel(); // pending cancel

    JobItem item = MakeFileItem(96, src, dst, 4096);
    item.state = ItemState::Copying;

    REQUIRE_FALSE(CopyEngineTestPeer::VerifyCopiedFile(engine, item, src, dst));
    REQUIRE(item.state == ItemState::Cancelled);
    REQUIRE(item.errorCode == ERROR_OPERATION_ABORTED);
    REQUIRE(engine.GetProgress().failedFiles == 0);
}

// ---------------------------------------------------------------------------------------
// Fourth-pass nit regressions (P2-39/P2-40, P2-41, P2-43)
// ---------------------------------------------------------------------------------------

TEST_CASE("P2-40 failed Start does not deadlock on a blocking user callback",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_40_deadlock");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_40_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_40_dst.bin");
    CreateFileWithPattern(src, 4096);
    CreateFileWithPattern(dst, 1024); // conflict would be reachable if a worker processed it

    CopyOptions options = StreamingOptions();
    options.workers = 3;
    options.conflict = ConflictPolicy::Ask;

    CopyEngine engine;
    std::atomic<bool> callbackEntered{ false };
    engine.SetConflictCallback([&callbackEntered](const JobItem& /*item*/,
                                                  const std::wstring& /*dest*/) {
        callbackEntered.store(true, std::memory_order_release);
        // Load-bearing on purpose: this simulates a blocking user callback. The start gate must
        // keep workers away from the queue, so the callback is never entered and this sleep is
        // never executed; if the gate regressed, Start would wait ~3 s and the assertion below
        // would catch it.
        std::this_thread::sleep_for(std::chrono::seconds(3));
        return ConflictResolution::Skip;
    });

    const auto startTime = std::chrono::steady_clock::now();
    {
        WorkerCreationFailureScope failureScope(1);
        REQUIRE_FALSE(engine.Start({ MakeFileItem(97, src, dst, 4096) }, options));
    }
    const auto elapsed = std::chrono::steady_clock::now() - startTime;

    // The start gate keeps workers away from the queue, so no callback runs and Start does not
    // wait for a blocked callback (P2-40).
    REQUIRE_FALSE(callbackEntered.load());
    REQUIRE(elapsed < std::chrono::seconds(2));
}

TEST_CASE("P2-41 WaitFor observes the completion phase (finalize stays sweepable)",
          "[CopyEngine][Regression][Nits]") {
    CopyEngine engine;

    // Simulate a worker inside CommitCompletion/FinalizeDirectoryMoves: the bounded wait must
    // not report completion while the completion phase is still pending, so the cancel sweep
    // keeps running and can abort a hung RemoveDirectoryW (P2-41).
    // P2-46: this is synthetic by design - there is no portable way to make RemoveDirectoryW
    // hang on local storage. It asserts the completion-phase gate that keeps the abort sweep
    // alive; the end-to-end abort of a hung network-share removal is structural-only.
    CopyEngineTestPeer::SetCompletionPending(engine, 1);
    REQUIRE_FALSE(engine.WaitFor(std::chrono::milliseconds(100)));

    CopyEngineTestPeer::SetCompletionPending(engine, 0);
    REQUIRE(engine.WaitFor(std::chrono::milliseconds(500)));
}

TEST_CASE("P2-43 verification I/O failure keeps its Win32 error, not ERROR_CRC",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_43_verifyio");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_43_src.bin");
    const std::wstring missingDst = PathUtils::CombinePath(dir, L"p2_43_missing_dst.bin");
    CreateFileWithPattern(src, 4096);

    CopyEngine engine;
    JobItem item = MakeFileItem(98, src, missingDst, 4096);
    item.state = ItemState::Copying;

    REQUIRE_FALSE(CopyEngineTestPeer::VerifyCopiedFile(engine, item, src, missingDst));
    REQUIRE(item.state == ItemState::Failed);
    // A missing/unreadable file is a verification I/O failure, not a content mismatch.
    REQUIRE(item.errorCode != ERROR_CRC);
    REQUIRE(item.errorCode == ERROR_FILE_NOT_FOUND);
    REQUIRE(engine.GetProgress().failedFiles == 1);
}

// ---------------------------------------------------------------------------------------
// Fifth-pass nit regressions (P2-3/P2-44 callback exception safety, P2-45 state ordering)
// ---------------------------------------------------------------------------------------

TEST_CASE("P2-3 throwing progress callback does not break a run",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_3_progress_throw");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_3_progress_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_3_progress_dst.bin");
    const size_t size = 2 * 1024 * 1024;
    CreateFileWithPattern(src, size);

    CopyEngine engine;
    std::atomic<int> callbackCalls{ 0 };
    engine.SetProgressCallback([&callbackCalls](const CopyProgress& /*progress*/) {
        callbackCalls.fetch_add(1, std::memory_order_relaxed);
        throw 42; // must be swallowed by the engine
    });

    REQUIRE(engine.Start({ MakeFileItem(100, src, dst, size) }, StreamingOptions()));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(callbackCalls.load() > 0);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("P2-3 throwing item-status callback keeps a failed Start safe and reusable",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_3_item_throw");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_3_item_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_3_item_dst.bin");
    const size_t size = 256 * 1024;
    CreateFileWithPattern(src, size);

    CopyOptions options = StreamingOptions();
    options.workers = 3;

    CopyEngine engine;
    std::atomic<bool> callbackEntered{ false };
    engine.SetItemStatusCallback([&callbackEntered](const JobItem& /*item*/) {
        callbackEntered.store(true, std::memory_order_release);
        throw 42; // rollback drains a Cancelled item -> this throws during Start
    });

    {
        WorkerCreationFailureScope failureScope(1);
        REQUIRE_FALSE(engine.Start({ MakeFileItem(101, src, dst, size) }, options));
    }

    // P2-44: the throw is swallowed and the engine invariants were restored before notifying,
    // so the failed Start leaves a usable engine rather than m_isRunning=true with no pool.
    REQUIRE(callbackEntered.load());
    REQUIRE_FALSE(engine.IsRunning());
    REQUIRE_FALSE(engine.IsCancelled());
    REQUIRE(engine.GetState() == EngineState::Idle);

    engine.SetItemStatusCallback(nullptr);
    const std::wstring src2 = PathUtils::CombinePath(dir, L"p2_3_item_src2.bin");
    const std::wstring dst2 = PathUtils::CombinePath(dir, L"p2_3_item_dst2.bin");
    CreateFileWithPattern(src2, size);
    REQUIRE(engine.Start({ MakeFileItem(102, src2, dst2, size) }, options));
    REQUIRE(engine.WaitFor(std::chrono::seconds(10)));
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(CompareFileContents(src2, dst2));
}

TEST_CASE("P2-3 throwing conflict callback resolves to Skip",
          "[CopyEngine][Regression][Nits]") {
    supercopy_test::TempDir tempDir(L"p2_3_conflict_throw");
    const std::wstring& dir = tempDir.Path();
    const std::wstring src = PathUtils::CombinePath(dir, L"p2_3_conflict_src.bin");
    const std::wstring dst = PathUtils::CombinePath(dir, L"p2_3_conflict_dst.bin");
    CreateFileWithPattern(src, 64 * 1024);
    CreateFileWithPattern(dst, 1024); // pre-existing destination -> conflict

    CopyOptions options = StreamingOptions();
    options.conflict = ConflictPolicy::Ask;

    CopyEngine engine;
    engine.SetConflictCallback([](const JobItem& /*item*/, const std::wstring& /*dest*/)
                                   -> ConflictResolution {
        throw 42; // safe default must be Skip, never Overwrite
    });

    REQUIRE(engine.Start({ MakeFileItem(103, src, dst, 64 * 1024) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(engine.GetProgress().skippedFiles == 1);
    REQUIRE(engine.GetProgress().failedFiles == 0);
    // The pre-existing destination is untouched by a Skip.
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 1024);
}




