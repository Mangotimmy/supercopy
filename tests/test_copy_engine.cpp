#include "catch.hpp"
#include "core/CopyEngine.h"
#include "core/PathUtils.h"
#include "core/MetadataHandler.h"
#include "test_temp_dir.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <mutex>
#include <thread>
#include <vector>

using namespace supercopy;

// Deterministic pause barrier (P2-32): the worker requests Pause() from its own progress
// callback after the first chunk has been transferred, so a scheduling delay on the test
// thread can never let the copy finish before the pause is applied. No sequencing sleeps.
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

static void CreateFileWithPattern(const std::wstring& path, size_t sizeBytes) {
    std::wstring ext = PathUtils::ToExtendedPath(path);
    HANDLE h = CreateFileW(
        ext.c_str(),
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
        PathUtils::ToExtendedPath(path1).c_str(),
        GENERIC_READ,
        FILE_SHARE_READ,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_SEQUENTIAL_SCAN,
        nullptr
    ));
    ScopedHandle h2(CreateFileW(
        PathUtils::ToExtendedPath(path2).c_str(),
        GENERIC_READ,
        FILE_SHARE_READ,
        nullptr,
        OPEN_EXISTING,
        FILE_FLAG_SEQUENTIAL_SCAN,
        nullptr
    ));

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

static JobItem MakeItem(uint64_t id, const std::wstring& src, const std::wstring& dst, uint64_t size, JobKind kind) {
    JobItem item;
    item.id = id;
    item.source = src;
    item.destination = dst;
    item.size = size;
    item.kind = kind;
    return item;
}

TEST_CASE("CopyEngine Regular Streaming Copy & Verification", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_stream");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"stream_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"stream_dst.bin");

    size_t fileSize = 1024 * 1024; // 1 MB
    CreateFileWithPattern(src, fileSize);

    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 64 * 1024;
    options.smallFileBytes = 0; // Force streaming loop
    options.verify = true;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(1, src, dst, fileSize, JobKind::Copy) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == fileSize);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("CopyEngine Zero-Byte File Copy", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_zero");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"zero_src.txt");
    std::wstring dst = PathUtils::CombinePath(dir, L"zero_dst.txt");

    CreateFileWithPattern(src, 0);

    CopyOptions options;
    options.workers = 1;
    options.smallFileBytes = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(2, src, dst, 0, JobKind::Copy) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 0);
}

TEST_CASE("CopyEngine Move Semantics (Same Volume Fast Rename)", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_move");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"move_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"move_dst.bin");

    CreateFileWithPattern(src, 256 * 1024);

    CopyOptions options;
    options.workers = 1;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(3, src, dst, 256 * 1024, JobKind::Move) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE_FALSE(PathUtils::FileExists(src));
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == 256 * 1024);
}

TEST_CASE("CopyEngine Pause and Resume", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_pause");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"pause_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"pause_dst.bin");

    size_t fileSize = 8 * 1024 * 1024; // 8 MB: large enough that Pause() wins the race
    CreateFileWithPattern(src, fileSize);

    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 64 * 1024;
    options.smallFileBytes = 0;

    CopyEngine engine;
    // Deterministic barrier: pause is requested by the worker after the first chunk, so this
    // can never race a fast 8 MiB copy (P2-32).
    WorkerPauseBarrier pauseBarrier(engine);
    REQUIRE(engine.Start({ MakeItem(4, src, dst, fileSize, JobKind::Copy) }, options));

    REQUIRE(pauseBarrier.Wait(std::chrono::seconds(5)));
    REQUIRE(engine.IsPaused());
    REQUIRE(engine.GetState() == EngineState::Paused);

    engine.Resume();
    REQUIRE_FALSE(engine.IsPaused());

    engine.Wait();
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == fileSize);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("CopyEngine Cancel with Partial Destination Cleanup", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_cancel");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"cancel_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"cancel_dst.bin");

    // Large enough that the cancel always lands mid-transfer, even on a very fast SSD.
    size_t fileSize = 64 * 1024 * 1024; // 64 MB
    CreateFileWithPattern(src, fileSize);

    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 32 * 1024;
    options.smallFileBytes = 0;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(5, src, dst, fileSize, JobKind::Copy) }, options));

    // Cancel as soon as at least one chunk has been transferred, so this is deterministic
    // (no sleep-based race with fast completion). The 1 ms poll is a load-bearing backoff for
    // observing atomics, not sequencing between threads.
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(5);
    while (engine.GetProgress().completedBytes == 0 &&
           engine.IsRunning() &&
           std::chrono::steady_clock::now() < deadline) {
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    engine.Cancel();
    engine.Wait();

    REQUIRE(engine.IsCancelled());
    // Partial file MUST be cleaned up on cancel
    REQUIRE_FALSE(PathUtils::FileExists(dst));
}

TEST_CASE("CopyEngine Read-Only Target Overwrite", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_readonly");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"ro_src.txt");
    std::wstring dst = PathUtils::CombinePath(dir, L"ro_dst.txt");

    CreateFileWithPattern(src, 1024);
    CreateFileWithPattern(dst, 2048);

    // Mark destination read-only
    MetadataHandler::SetAttributes(dst, FILE_ATTRIBUTE_READONLY);
    REQUIRE((MetadataHandler::GetAttributes(dst) & FILE_ATTRIBUTE_READONLY) != 0);

    CopyOptions options;
    options.workers = 1;
    options.conflict = ConflictPolicy::Overwrite;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(6, src, dst, 1024, JobKind::Copy) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::GetFileSize(dst) == 1024);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("CopyEngine Locked File Simulation (Sharing Violation)", "[CopyEngine]") {
    supercopy_test::TempDir tempDir(L"engine_locked");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"locked_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"locked_dst.bin");

    CreateFileWithPattern(src, 1024);

    // Lock file exclusively with share mode 0
    ScopedHandle lockedHandle(CreateFileW(
        PathUtils::ToExtendedPath(src).c_str(),
        GENERIC_READ | GENERIC_WRITE,
        0, // Exclusive lock - no sharing
        nullptr,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        nullptr
    ));
    REQUIRE(lockedHandle.IsValid());

    CopyOptions options;
    options.workers = 1;
    options.retryCount = 0; // Fail immediately on sharing violation

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(7, src, dst, 1024, JobKind::Copy) }, options));
    engine.Wait();

    // The single job failed due to lock
    REQUIRE(engine.GetState() == EngineState::Failed);
    REQUIRE_FALSE(PathUtils::FileExists(dst));
}

TEST_CASE("CopyEngine Truncates Destination When item.size Is Too Large", "[CopyEngine]") {
    // P0-3 regression: the destination used to be pre-extended to item.size and never
    // truncated, so a stale/oversized item.size produced a zero-padded destination.
    supercopy_test::TempDir tempDir(L"engine_prealloc");
    const std::wstring& dir = tempDir.Path();
    std::wstring src = PathUtils::CombinePath(dir, L"prealloc_src.bin");
    std::wstring dst = PathUtils::CombinePath(dir, L"prealloc_dst.bin");

    const size_t realSize = 64 * 1024;       // 64 KiB on disk
    const uint64_t reportedSize = 4 * 1024 * 1024; // but the item claims 4 MiB
    CreateFileWithPattern(src, realSize);

    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 16 * 1024;
    options.smallFileBytes = 0; // Force the streaming (pre-allocating) path
    options.verify = false;

    CopyEngine engine;
    REQUIRE(engine.Start({ MakeItem(8, src, dst, reportedSize, JobKind::Copy) }, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst));
    REQUIRE(PathUtils::GetFileSize(dst) == realSize);
    REQUIRE(CompareFileContents(src, dst));
}

TEST_CASE("CopyEngine Reuse After Cancel", "[CopyEngine]") {
    // P1-1 regression: Start -> Cancel -> Start must actually copy (Clear()/Seal() state
    // must be reset instead of leaving the queue shut down).
    supercopy_test::TempDir tempDir(L"engine_reuse");
    const std::wstring& dir = tempDir.Path();

    CopyOptions options;
    options.workers = 1;
    options.bufferBytes = 64 * 1024;
    options.smallFileBytes = 0;

    CopyEngine engine;

    std::wstring src1 = PathUtils::CombinePath(dir, L"reuse_src1.bin");
    std::wstring dst1 = PathUtils::CombinePath(dir, L"reuse_dst1.bin");
    CreateFileWithPattern(src1, 1024 * 1024);
    REQUIRE(engine.Start({ MakeItem(9, src1, dst1, 1024 * 1024, JobKind::Copy) }, options));
    engine.Cancel();
    engine.Wait();
    REQUIRE(engine.IsCancelled());

    std::wstring src2 = PathUtils::CombinePath(dir, L"reuse_src2.bin");
    std::wstring dst2 = PathUtils::CombinePath(dir, L"reuse_dst2.bin");
    const size_t secondSize = 512 * 1024;
    CreateFileWithPattern(src2, secondSize);

    REQUIRE(engine.Start({ MakeItem(10, src2, dst2, secondSize, JobKind::Copy) }, options));
    engine.Wait();

    REQUIRE_FALSE(engine.IsCancelled());
    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(PathUtils::FileExists(dst2));
    REQUIRE(PathUtils::GetFileSize(dst2) == secondSize);
    REQUIRE(CompareFileContents(src2, dst2));
}

TEST_CASE("CopyEngine Parallel Workers Copy Every File", "[CopyEngine]") {
    // Exercises concurrent TriggerProgressUpdate() (throttle timestamp race, P0-2) and the
    // sealed queue under several workers at once.
    supercopy_test::TempDir tempDir(L"engine_parallel");
    const std::wstring& dir = tempDir.Path();

    const int fileCount = 6;
    const size_t fileSize = 512 * 1024;
    std::vector<JobItem> items;
    for (int i = 0; i < fileCount; ++i) {
        const std::wstring name = L"parallel_" + std::to_wstring(i);
        std::wstring src = PathUtils::CombinePath(dir, name + L"_src.bin");
        std::wstring dst = PathUtils::CombinePath(dir, name + L"_dst.bin");
        CreateFileWithPattern(src, fileSize);
        items.push_back(MakeItem(static_cast<uint64_t>(100 + i), src, dst, fileSize, JobKind::Copy));
    }

    CopyOptions options;
    options.workers = 4;
    options.bufferBytes = 64 * 1024;
    options.smallFileBytes = 0;
    options.verify = true;

    std::atomic<int> progressReports{ 0 };
    CopyEngine engine;
    engine.SetProgressCallback([&progressReports](const CopyProgress& /*progress*/) {
        progressReports.fetch_add(1, std::memory_order_relaxed);
    });

    REQUIRE(engine.Start(items, options));
    engine.Wait();

    REQUIRE(engine.GetState() == EngineState::Completed);
    REQUIRE(engine.GetProgress().completedFiles == static_cast<uint64_t>(fileCount));
    REQUIRE(progressReports.load() > 0);

    for (const JobItem& item : items) {
        REQUIRE(PathUtils::FileExists(item.destination));
        REQUIRE(PathUtils::GetFileSize(item.destination) == fileSize);
        REQUIRE(CompareFileContents(item.source, item.destination));
    }
}
