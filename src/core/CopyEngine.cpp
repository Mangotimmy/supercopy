#include "CopyEngine.h"
#include "PathUtils.h"
#include "ConflictResolver.h"
#include "MetadataHandler.h"
#include <bcrypt.h>
#include <algorithm>
#include <cwctype>
#include <unordered_map>

namespace supercopy {

#ifdef SUPERCOPY_TEST_HOOKS
// Test-only injection seam (P2-33); compiled only into the test core library (P2-42).
std::atomic<int> CopyEngine::s_testFailWorkerCreationAfter{ -1 };
#endif

namespace {
// DESIGN.md §7.6: post progress at most every 50 ms (~20 Hz).
constexpr int64_t kProgressThrottleNs = 50LL * 1000 * 1000;

// Canonical key used for O(n) leaf-directory bookkeeping: no extended prefix, no trailing
// separators, lower-cased. Paths from ScanDirectory are already absolute; NormalizePath also
// makes caller-supplied relative paths comparable (P2-27).
std::wstring CanonicalPathKey(const std::wstring& path) {
    // Deliberately no NormalizePath()/GetFullPathNameW() here: this runs once per item in
    // Start() and a syscall per item would keep the owner-thread stall O(n). Paths from
    // ScanDirectory are already absolute/normalized; for caller-supplied relative paths the
    // ancestor walk still works because both the directory and its children share the form.
    std::wstring key = PathUtils::StripExtendedPrefix(path);
    std::replace(key.begin(), key.end(), L'/', L'\\');
    while (!key.empty() && key.back() == L'\\') {
        key.pop_back();
    }
    std::transform(key.begin(), key.end(), key.begin(), [](wchar_t character) {
        return static_cast<wchar_t>(::towlower(character));
    });
    return key;
}

// A same-volume directory rename is only safe without a complete job item list when the
// source directory is genuinely empty (P2-27). Cannot prove emptiness -> false.
bool IsDirectoryEmpty(const std::wstring& path) {
    const std::wstring pattern =
        PathUtils::CombinePath(PathUtils::ToExtendedPath(path), L"*");
    WIN32_FIND_DATAW findData{};
    ScopedFindHandle findHandle(FindFirstFileW(pattern.c_str(), &findData));
    if (!findHandle.IsValid()) {
        return false;
    }
    do {
        if (wcscmp(findData.cFileName, L".") != 0 && wcscmp(findData.cFileName, L"..") != 0) {
            return false;
        }
    } while (FindNextFileW(findHandle.Get(), &findData));
    return true;
}

// Staging names embed the process id plus a process-wide atomic counter, so two engines,
// two SuperCopy instances, or two concurrent copies to the same destination never collide
// (P2-24). A crashed process can leave such a file behind; it is inert and never reused.
std::atomic<uint64_t> g_stagingCounter{ 0 };

std::wstring MakeStagingPath(const std::wstring& dstExt) {
    return dstExt + L".supercopy_tmp_" +
           std::to_wstring(static_cast<unsigned long>(GetCurrentProcessId())) + L"_" +
           std::to_wstring(g_stagingCounter.fetch_add(1, std::memory_order_relaxed));
}

// Every user callback goes through these helpers: a throwing UI callback must never escape a
// worker thread (std::terminate) or corrupt engine state (P2-3/P2-44). A throwing conflict
// callback resolves to Skip - the safe default - and never to Overwrite.
void SafeInvokeProgress(const ProgressCallback& callback, const CopyProgress& progress) {
    if (!callback) {
        return;
    }
    try {
        callback(progress);
    } catch (...) {
        // Swallowed: a faulty progress callback must not break the transfer.
    }
}

void SafeInvokeItemStatus(const ItemStatusCallback& callback, const JobItem& item) {
    if (!callback) {
        return;
    }
    try {
        callback(item);
    } catch (...) {
        // Swallowed: a faulty item-status callback must not break the transfer.
    }
}

ConflictResolution SafeInvokeConflict(const ConflictCallback& callback, const JobItem& item,
                                     const std::wstring& destination) {
    if (!callback) {
        return ConflictResolution::Skip;
    }
    try {
        return callback(item, destination);
    } catch (...) {
        return ConflictResolution::Skip; // safe default; never silently overwrite
    }
}

void SafeInvokeStateChange(const StateChangeCallback& callback, EngineState oldState,
                           EngineState newState) {
    if (!callback) {
        return;
    }
    try {
        callback(oldState, newState);
    } catch (...) {
        // Swallowed: a faulty state-change callback must not break the engine.
    }
}
}

CopyEngine::CopyEngine() {
    m_pauseEvent.Reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
    // Manual-reset, initially closed: workers wait here until Start() has created the whole
    // pool and sealed the queue (two-phase start gate, P2-39/P2-40).
    m_startGateEvent.Reset(CreateEventW(nullptr, TRUE, FALSE, nullptr));
    m_lastProgressReportTimeNs.store(0, std::memory_order_relaxed);
}

CopyEngine::~CopyEngine() {
    // Stop invoking user callbacks before tearing the run down: their captures (UI objects)
    // may already be destroyed at this point, and Cancel()/Wait() would otherwise fire
    // progress/state callbacks into a partially destroyed UI (P2-4).
    {
        std::lock_guard<std::mutex> lock(m_callbackMutex);
        m_progressCallback = nullptr;
        m_itemStatusCallback = nullptr;
        m_conflictCallback = nullptr;
    }
    m_stateMachine.SetStateChangeCallback(nullptr);

    Cancel();
    Wait();
}

bool CopyEngine::Start(const std::vector<JobItem>& items, const CopyOptions& options) {
    if (items.empty()) {
        return false;
    }
    if (m_isRunning.load()) {
        return false;
    }
    if (!m_pauseEvent.IsValid()) {
        // Without the pause event the pause/resume contract cannot be honoured; refusing to
        // start is safer than a 100% CPU fallback spin (P2-14).
        return false;
    }
    if (!m_startGateEvent.IsValid()) {
        // Without the start gate a partially created pool could observe/consume the queue
        // (P2-39); refuse to start.
        return false;
    }

    // Reap worker threads left over from a previous run (they are already exiting or
    // exited whenever m_isRunning is false). Joining before mutating engine state keeps
    // Start -> complete -> Start safe even if Wait() was not called. A worker callback must
    // never start a run re-entrantly (P2-29).
    if (!JoinWorkers()) {
        return false;
    }
    m_stateMachine.Reset();

    m_cancelRequested.store(false);
    m_isPaused.store(false);
    SetEvent(m_pauseEvent.Get());

    {
        std::lock_guard<std::mutex> lock(m_dirMoveMutex);
        m_pendingDirectoryMoves.clear();
    }
    {
        std::lock_guard<std::mutex> lock(m_workerHandlesMutex);
        m_workerHandles.clear();
    }
    m_leafDirectoryIds.clear();

    m_options = options;
    m_totalFiles.store(items.size());
    m_completedFiles.store(0);
    m_failedFiles.store(0);
    m_skippedFiles.store(0);
    m_completedBytes.store(0);

    uint64_t totalBytes = 0;
    for (const auto& item : items) {
        totalBytes += item.size;
    }
    m_totalBytes.store(totalBytes);

    {
        std::lock_guard<std::mutex> lock(m_speedMutex);
        m_speedSamples.clear();
    }

    m_lastProgressReportTimeNs.store(0, std::memory_order_relaxed);

    // O(n * path-depth) leaf-directory detection (P2-27): a directory is rename-eligible only
    // when no other job item lives inside it. Walk every item's ancestors once and mark the
    // directories found there as non-leaf, instead of comparing every pair (O(n^2)).
    // The runtime IsDirectoryEmpty() check in ProcessDirectoryItem additionally protects
    // against partial item lists and un-normalized caller paths.
    std::unordered_map<std::wstring, uint64_t> directoryIdsByKey;
    for (const JobItem& item : items) {
        if (item.isDirectory) {
            directoryIdsByKey[CanonicalPathKey(item.source)] = item.id;
        }
    }
    std::unordered_set<uint64_t> nonLeafDirectoryIds;
    for (const JobItem& item : items) {
        const std::wstring key = CanonicalPathKey(item.source);
        size_t separator = key.find_last_of(L"\\/");
        while (separator != std::wstring::npos && separator > 0) {
            const std::wstring parentKey = key.substr(0, separator);
            const auto found = directoryIdsByKey.find(parentKey);
            if (found != directoryIdsByKey.end()) {
                nonLeafDirectoryIds.insert(found->second);
            }
            separator = parentKey.find_last_of(L"\\/");
        }
    }
    for (const auto& entry : directoryIdsByKey) {
        if (nonLeafDirectoryIds.count(entry.second) == 0) {
            m_leafDirectoryIds.insert(entry.second);
        }
    }

    // Fresh run: Clear() resets a previous cancel/shutdown/seal, then the batch is
    // published and sealed so idle workers know when the run is over (P0-1).
    m_queue.Clear();
    m_queue.PushBatch(items);
    m_queue.Seal();

    // Two-phase start: keep the gate closed until every worker thread exists.
    m_startGateOpen.store(false, std::memory_order_release);
    ResetEvent(m_startGateEvent.Get());

    // Queued is published before the pool exists; Copying is only published once the whole
    // pool is complete (below), so a failed Start never reads as a run that started (P2-45).
    m_stateMachine.TransitionTo(EngineState::Queued);

    const int workerCount = m_options.GetEffectiveWorkers();
    m_activeWorkers.store(workerCount);
    m_isRunning.store(true);

    // std::thread construction can throw (thread/memory exhaustion). A half-created pool must
    // be rolled back: otherwise m_activeWorkers can never reach zero and Cancel()/Wait()/
    // ~CopyEngine spin forever (P2-33). The workers cannot process anything before the gate is
    // opened, so a failed Start leaves no files and no counter residue (P2-39/P2-40).
    bool launchFailed = false;
    for (int i = 0; i < workerCount; ++i) {
#ifdef SUPERCOPY_TEST_HOOKS
        const int failAfter = s_testFailWorkerCreationAfter.load(std::memory_order_relaxed);
        if (failAfter >= 0 && i >= failAfter) {
            launchFailed = true;
            break;
        }
#endif
        try {
            m_workers.emplace_back(&CopyEngine::WorkerThreadLoop, this, i);
        } catch (...) {
            launchFailed = true;
            break;
        }
    }

    if (launchFailed) {
        RollbackFailedStart();
        return false;
    }

    // The pool is complete and the queue is sealed: publish the running state, then let the
    // workers consume the queue through the gate. A failed Start stops at Queued -> Idle.
    m_stateMachine.TransitionTo(EngineState::Copying);
    m_startGateOpen.store(true, std::memory_order_release);
    SetEvent(m_startGateEvent.Get());

    TriggerProgressUpdate(true);
    return true;
}

void CopyEngine::Pause() {
    if (!m_isRunning.load() || m_isPaused.load()) {
        return;
    }
    if (m_pauseEvent.IsValid()) {
        ResetEvent(m_pauseEvent.Get());
    }
    m_isPaused.store(true);
    m_stateMachine.TransitionTo(EngineState::Paused);
}

void CopyEngine::Resume() {
    if (!m_isPaused.load()) {
        return;
    }
    if (m_pauseEvent.IsValid()) {
        SetEvent(m_pauseEvent.Get());
    }
    m_isPaused.store(false);
    m_stateMachine.TransitionTo(EngineState::Copying);
}

void CopyEngine::Cancel() {
    const bool firstRequest = !m_cancelRequested.exchange(true);
    // Always sweep, even on repeated calls: the cancellation flag check and the next blocking
    // ReadFile are not atomic, so I/O that started after an earlier sweep must be aborted too
    // (P2-23). The worker handles are owned by the workers and protected by the mutex.
    AbortInFlightIO();

    if (!firstRequest) {
        return;
    }
    if (m_pauseEvent.IsValid()) {
        SetEvent(m_pauseEvent.Get());
    }
    m_queue.Shutdown();
    m_stateMachine.TransitionTo(EngineState::Cancelled);
}

void CopyEngine::AbortInFlightIO() {
    std::lock_guard<std::mutex> lock(m_workerHandlesMutex);
    for (HANDLE workerHandle : m_workerHandles) {
        if (workerHandle != nullptr && workerHandle != INVALID_HANDLE_VALUE) {
            CancelSynchronousIo(workerHandle);
        }
    }
}

bool CopyEngine::IsWorkerThread() const {
    const std::thread::id self = std::this_thread::get_id();
    for (const auto& worker : m_workers) {
        if (worker.joinable() && worker.get_id() == self) {
            return true;
        }
    }
    return false;
}

bool CopyEngine::JoinWorkers() {
    // A callback invoked on a worker thread must never join itself. Never detach an
    // engine-owned worker: it keeps using `this` after Wait() returns (P2-5).
    if (IsWorkerThread()) {
        return false;
    }
    for (auto& worker : m_workers) {
        if (worker.joinable()) {
            worker.join();
        }
    }
    m_workers.clear();
    return true;
}

bool CopyEngine::JoinWorkersWithCancelSweep() {
    if (IsWorkerThread()) {
        return false;
    }
    if (m_cancelRequested.load()) {
        // Keep aborting synchronous I/O while any worker is alive. The completion phase is
        // included so a hung RemoveDirectoryW in FinalizeDirectoryMoves stays abortable
        // (P2-41), while chunk I/O has already finished by then (P2-23).
        while (m_activeWorkers.load() > 0 || m_completionPending.load() > 0) {
            AbortInFlightIO();
            std::unique_lock<std::mutex> lock(m_workerCompletionMutex);
            m_workerCompletionCv.wait_for(lock, std::chrono::milliseconds(50), [this]() {
                return m_activeWorkers.load() == 0 && m_completionPending.load() == 0;
            });
        }
    }
    return JoinWorkers();
}

void CopyEngine::RollbackFailedStart() {
    // Open the start gate in ABORT mode: workers that are still waiting for the full pool exit
    // without ever touching the queue, callbacks or counters, so joining them cannot deadlock
    // on a blocking user callback and a failed Start creates no files (P2-39/P2-40).
    m_startGateOpen.store(false, std::memory_order_release);
    SetEvent(m_startGateEvent.Get());

    // Defensive: a worker that somehow got past the gate is stopped by the normal cancel path.
    m_cancelRequested.store(true);
    if (m_pauseEvent.IsValid()) {
        SetEvent(m_pauseEvent.Get());
    }
    m_queue.Shutdown();
    AbortInFlightIO();

    for (auto& worker : m_workers) {
        if (worker.joinable()) {
            worker.join();
        }
    }
    m_workers.clear();
    m_activeWorkers.store(0);
    m_completionPending.store(0);

    // Reset every counter: GetProgress() must not expose a partial run after Start() failed.
    m_totalFiles.store(0);
    m_completedFiles.store(0);
    m_failedFiles.store(0);
    m_skippedFiles.store(0);
    m_totalBytes.store(0);
    m_completedBytes.store(0);
    m_lastProgressReportTimeNs.store(0, std::memory_order_relaxed);
    {
        std::lock_guard<std::mutex> lock(m_speedMutex);
        m_speedSamples.clear();
    }
    {
        std::lock_guard<std::mutex> lock(m_workerHandlesMutex);
        m_workerHandles.clear();
    }
    {
        // A failed Start must never delete source directories later.
        std::lock_guard<std::mutex> lock(m_dirMoveMutex);
        m_pendingDirectoryMoves.clear();
    }

    // Restore every engine invariant BEFORE invoking any user callback: even an unexpected
    // throw can then never leave Start() unwinding with m_isRunning still true and no pool
    // (P2-44). The engine must be reusable/Idle at this point.
    m_isRunning.store(false);
    m_isPaused.store(false);
    m_cancelRequested.store(false);
    m_stateMachine.Reset();

    // No item was processed. Give the still-queued items a terminal Cancelled status so UI
    // rows cannot stay "Queued" after a failed Start (P2-39); notifications are exception-safe
    // (P2-3/P2-44).
    std::vector<JobItem> dropped;
    m_queue.Drain(dropped);
    m_queue.Clear();
    for (JobItem& item : dropped) {
        item.state = ItemState::Cancelled;
        NotifyItemStatus(item);
    }
}

void CopyEngine::CommitCompletion() {
    m_isRunning.store(false);
    FinalizeDirectoryMoves();

    if (m_cancelRequested.load()) {
        MarkQueuedItemsCancelled();
        m_stateMachine.TransitionTo(EngineState::Cancelled);
    } else if (m_failedFiles.load() > 0 && m_completedFiles.load() == 0) {
        m_stateMachine.TransitionTo(EngineState::Failed);
    } else {
        m_stateMachine.TransitionTo(EngineState::Completed);
    }

    TriggerProgressUpdate(true);
}

void CopyEngine::Wait() {
    if (!JoinWorkersWithCancelSweep()) {
        // Called from a worker callback: not all workers could be joined, so do not commit a
        // terminal state here. The last worker (or the owner thread) commits it later (P2-29).
        return;
    }
    CommitCompletion();
}

bool CopyEngine::WaitFor(std::chrono::milliseconds timeout) {
    if (IsWorkerThread()) {
        return false; // cannot join ourselves; the run is not finished from the caller's view
    }

    const auto deadline = std::chrono::steady_clock::now() + timeout;
    while (m_activeWorkers.load() != 0 || m_completionPending.load() != 0) {
        if (m_cancelRequested.load()) {
            AbortInFlightIO();
        }
        const auto now = std::chrono::steady_clock::now();
        if (now >= deadline) {
            return false;
        }
        const auto remainingMs =
            std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now);
        const auto slice = remainingMs < std::chrono::milliseconds(50)
                               ? remainingMs
                               : std::chrono::milliseconds(50);
        std::unique_lock<std::mutex> lock(m_workerCompletionMutex);
        if (m_workerCompletionCv.wait_for(lock, slice, [this]() {
                return m_activeWorkers.load() == 0 && m_completionPending.load() == 0;
            })) {
            break;
        }
    }

    if (!JoinWorkersWithCancelSweep()) {
        return false;
    }
    CommitCompletion();
    return true;
}

bool CopyEngine::ClassifyFailure(JobItem& item, DWORD errorCode, const std::wstring& failureMessage) {
    // A user-requested Cancel() (or I/O aborted by it via CancelSynchronousIo) must never be
    // reported as Failed (P2-22).
    if (m_cancelRequested.load() || errorCode == ERROR_OPERATION_ABORTED) {
        item.state = ItemState::Cancelled;
        item.errorCode = errorCode;
        item.errorMessage = L"Operation cancelled";
        return true;
    }

    item.state = ItemState::Failed;
    item.errorCode = errorCode;
    item.errorMessage = failureMessage;
    m_failedFiles.fetch_add(1);
    return false;
}

bool CopyEngine::RemoveStagingFile(const std::wstring& stagingExt) {
    if (stagingExt.empty()) {
        return true;
    }
    if (DeleteFileW(stagingExt.c_str())) {
        return true;
    }
    const DWORD deleteError = GetLastError();
    if (deleteError == ERROR_FILE_NOT_FOUND || deleteError == ERROR_PATH_NOT_FOUND) {
        return true;
    }

    // Clear a read-only staging file and retry once; report the failure if it still sticks.
    const DWORD attrs = GetFileAttributesW(stagingExt.c_str());
    if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY) != 0) {
        SetFileAttributesW(stagingExt.c_str(),
                           attrs & ~static_cast<DWORD>(FILE_ATTRIBUTE_READONLY));
        if (DeleteFileW(stagingExt.c_str())) {
            return true;
        }
    }
    return false;
}

bool CopyEngine::RemovePartialDestination(const std::wstring& dstExt) {
    if (dstExt.empty()) {
        return true;
    }
    if (DeleteFileW(dstExt.c_str())) {
        return true;
    }
    const DWORD deleteError = GetLastError();
    if (deleteError == ERROR_FILE_NOT_FOUND || deleteError == ERROR_PATH_NOT_FOUND) {
        return true;
    }

    // A partial file can inherit a read-only attribute from the destination it replaced;
    // clear it and retry once before reporting failure (P2-36).
    const DWORD attrs = GetFileAttributesW(dstExt.c_str());
    if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY) != 0) {
        SetFileAttributesW(dstExt.c_str(),
                           attrs & ~static_cast<DWORD>(FILE_ATTRIBUTE_READONLY));
        if (DeleteFileW(dstExt.c_str())) {
            return true;
        }
    }
    return false;
}

bool CopyEngine::VerifyCopiedFile(JobItem& item, const std::wstring& srcPath,
                                  const std::wstring& dstPath) {
    DWORD verifyError = ERROR_SUCCESS;
    if (VerifyFileChecksum(srcPath, dstPath, verifyError)) {
        return true;
    }

    // A cancelled/aborted verification is Cancelled; a genuine content mismatch is Failed with
    // ERROR_CRC; an I/O failure while hashing keeps its own error code (P2-38/P2-43).
    DWORD errorCode = verifyError;
    std::wstring message = L"Checksum mismatch: source and destination differ";
    if (m_cancelRequested.load()) {
        errorCode = ERROR_OPERATION_ABORTED;
        message = L"Operation cancelled";
    } else if (verifyError != ERROR_CRC) {
        message = L"Checksum verification could not be completed: " +
                  FormatErrorMessage(verifyError);
    }

    ClassifyFailure(item, errorCode, message);
    return false;
}

bool CopyEngine::IsRunning() const {
    return m_isRunning.load();
}

bool CopyEngine::IsPaused() const {
    return m_isPaused.load();
}

bool CopyEngine::IsCancelled() const {
    return m_cancelRequested.load();
}

EngineState CopyEngine::GetState() const {
    return m_stateMachine.GetCurrentState();
}

CopyProgress CopyEngine::GetProgress() const {
    CopyProgress progress;
    progress.totalFiles = m_totalFiles.load();
    progress.completedFiles = m_completedFiles.load();
    progress.failedFiles = m_failedFiles.load();
    progress.skippedFiles = m_skippedFiles.load();
    progress.totalBytes = m_totalBytes.load();
    progress.completedBytes = m_completedBytes.load();
    CalculateSpeedAndEta(progress.currentSpeedBps, progress.etaSeconds);
    return progress;
}

void CopyEngine::SetProgressCallback(ProgressCallback callback) {
    std::lock_guard<std::mutex> lock(m_callbackMutex);
    m_progressCallback = std::move(callback);
}

void CopyEngine::SetItemStatusCallback(ItemStatusCallback callback) {
    std::lock_guard<std::mutex> lock(m_callbackMutex);
    m_itemStatusCallback = std::move(callback);
}

void CopyEngine::SetConflictCallback(ConflictCallback callback) {
    std::lock_guard<std::mutex> lock(m_callbackMutex);
    m_conflictCallback = std::move(callback);
}

void CopyEngine::SetStateChangeCallback(StateChangeCallback callback) {
    if (!callback) {
        m_stateMachine.SetStateChangeCallback(nullptr);
        return;
    }
    // Wrap once here so state-change callbacks are exception-safe everywhere they are invoked
    // (Start/CommitCompletion/Cancel/Pause/...): a faulty UI callback cannot break the engine.
    StateChangeCallback safeCallback =
        [callback = std::move(callback)](EngineState oldState, EngineState newState) {
            SafeInvokeStateChange(callback, oldState, newState);
        };
    m_stateMachine.SetStateChangeCallback(std::move(safeCallback));
}

void CopyEngine::WorkerThreadLoop(int /*workerId*/) {
    // Duplicate our thread handle so Cancel() can abort a blocking synchronous ReadFile or
    // WriteFile with CancelSynchronousIo instead of hanging forever (P1-5). The owner
    // thread keeps the original std::thread for joining.
    HANDLE threadHandle = nullptr;
    if (DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(),
                        &threadHandle, THREAD_TERMINATE, FALSE, 0)) {
        std::lock_guard<std::mutex> lock(m_workerHandlesMutex);
        m_workerHandles.push_back(threadHandle);
    } else {
        threadHandle = nullptr;
    }

    // Two-phase start gate: wait until Start() has created the full pool and sealed the queue.
    // If Start() failed, the gate is opened in abort mode and the worker exits without ever
    // touching the queue, callbacks or counters (P2-39/P2-40).
    bool gateOpened = false;
    if (m_startGateEvent.IsValid()) {
        gateOpened = (WaitForSingleObject(m_startGateEvent.Get(), INFINITE) == WAIT_OBJECT_0) &&
                     m_startGateOpen.load(std::memory_order_acquire);
    }

    if (gateOpened) {
        std::vector<uint8_t> buffer(m_options.GetEffectiveBufferBytes());

        while (!m_cancelRequested.load()) {
            JobItem item;
            if (!m_queue.Pop(item, m_cancelRequested)) {
                break;
            }

            if (m_cancelRequested.load()) {
                break;
            }

            ProcessItem(item, buffer);
        }
    }

    // Announce the exit/completion phase before the active counter can reach zero, so the
    // cancel sweep keeps aborting (a hung RemoveDirectoryW stays cancellable, P2-41). The
    // sweep stops once every worker has left the completion phase.
    m_completionPending.fetch_add(1, std::memory_order_acq_rel);
    if (gateOpened && m_activeWorkers.fetch_sub(1) == 1) {
        // Last worker finishing. CommitCompletion() only posts callbacks; a callback that
        // re-enters Wait() from this tail is a no-op thanks to the worker-thread guard (P2-29).
        CommitCompletion();
    }
    m_completionPending.fetch_sub(1, std::memory_order_acq_rel);

    // Unregister the CancelSynchronousIo handle only AFTER CommitCompletion: finalize must
    // stay abortable on a hung share (P2-41), while P2-34 is preserved by
    // FinalizeDirectoryMoves classifying an aborted/pending-cancel removal as Cancelled.
    if (threadHandle != nullptr) {
        {
            std::lock_guard<std::mutex> lock(m_workerHandlesMutex);
            auto it = std::find(m_workerHandles.begin(), m_workerHandles.end(), threadHandle);
            if (it != m_workerHandles.end()) {
                m_workerHandles.erase(it);
            }
        }
        CloseHandle(threadHandle);
        threadHandle = nullptr;
    }

    // Wake bounded WaitFor() callers.
    {
        std::lock_guard<std::mutex> lock(m_workerCompletionMutex);
    }
    m_workerCompletionCv.notify_all();
}

void CopyEngine::NotifyItemStatus(const JobItem& item) {
    ItemStatusCallback statusCb;
    {
        std::lock_guard<std::mutex> lock(m_callbackMutex);
        statusCb = m_itemStatusCallback;
    }
    SafeInvokeItemStatus(statusCb, item);
}

void CopyEngine::WaitIfPaused(JobItem& item, bool& pausedNotified) {
    for (;;) {
        if (m_cancelRequested.load()) {
            return;
        }

        if (m_isPaused.load()) {
            if (!pausedNotified) {
                item.state = ItemState::Paused;
                NotifyItemStatus(item);
                pausedNotified = true;
            }
        } else if (pausedNotified) {
            item.state = ItemState::Copying;
            NotifyItemStatus(item);
            pausedNotified = false;
        }

        if (!m_pauseEvent.IsValid()) {
            // Emergency fallback: never busy-spin when the pause event is unusable (P2-14).
            Sleep(10);
            continue;
        }

        const DWORD waitResult = WaitForSingleObject(m_pauseEvent.Get(), 50);
        if (waitResult == WAIT_OBJECT_0) {
            if (pausedNotified) {
                item.state = ItemState::Copying;
                NotifyItemStatus(item);
                pausedNotified = false;
            }
            return;
        }
        if (waitResult == WAIT_FAILED) {
            // Treat a failed wait as an error, not as a timeout, and never spin (P2-14).
            Sleep(10);
        }
        // WAIT_TIMEOUT: loop, re-checking pause/cancel every 50 ms.
    }
}

void CopyEngine::FinalizeDirectoryMoves() {
    std::vector<JobItem> pending;
    {
        std::lock_guard<std::mutex> lock(m_dirMoveMutex);
        pending.swap(m_pendingDirectoryMoves);
    }
    if (pending.empty()) {
        return;
    }

    // Deepest paths first so children are removed before their parents.
    std::sort(pending.begin(), pending.end(), [](const JobItem& left, const JobItem& right) {
        return left.source.size() > right.source.size();
    });

    for (JobItem& item : pending) {
        const std::wstring ext = PathUtils::ToExtendedPath(item.source);
        const DWORD attrs = GetFileAttributesW(ext.c_str());
        if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY) != 0) {
            SetFileAttributesW(ext.c_str(), attrs & ~static_cast<DWORD>(FILE_ATTRIBUTE_READONLY));
        }

        if (RemoveDirectoryW(ext.c_str())) {
            continue;
        }
        const DWORD removeError = GetLastError();
        if (removeError == ERROR_FILE_NOT_FOUND || removeError == ERROR_PATH_NOT_FOUND) {
            continue; // Already gone; the move did happen.
        }

        // A cancel in progress may abort RemoveDirectoryW (ERROR_OPERATION_ABORTED): that is
        // a cancelled directory Move, not a failed one, and must not count as a failure
        // (P2-34).
        if (m_cancelRequested.load() || removeError == ERROR_OPERATION_ABORTED) {
            if (m_completedFiles.load() > 0) {
                m_completedFiles.fetch_sub(1);
            }
            item.state = ItemState::Cancelled;
            item.errorCode = removeError;
            item.errorMessage = L"Operation cancelled";
            NotifyItemStatus(item);
            continue;
        }

        // The source directory is still there, so this directory Move did not actually
        // happen. Do not claim it: turn the item into a visible failure (P2-28).
        if (m_completedFiles.load() > 0) {
            m_completedFiles.fetch_sub(1);
        }
        m_failedFiles.fetch_add(1);
        item.state = ItemState::Failed;
        item.errorCode = removeError;
        item.errorMessage = L"Source directory could not be removed after the move: " +
                            FormatErrorMessage(removeError);
        NotifyItemStatus(item);
    }
}

void CopyEngine::MarkQueuedItemsCancelled() {
    std::vector<JobItem> dropped;
    m_queue.Drain(dropped);
    for (JobItem& item : dropped) {
        item.state = ItemState::Cancelled;
        NotifyItemStatus(item);
    }
}

void CopyEngine::ProcessItem(JobItem& item, std::vector<uint8_t>& buffer) {
    // Per-item Queued state before work starts (DESIGN 14 per-item states; P2-13).
    item.state = ItemState::Queued;
    NotifyItemStatus(item);

    if (item.isDirectory) {
        ProcessDirectoryItem(item);
    } else {
        ProcessFileItem(item, buffer);
    }
}

void CopyEngine::ProcessDirectoryItem(JobItem& item) {
    item.state = ItemState::Copying;
    NotifyItemStatus(item);

    const std::wstring srcExt = PathUtils::ToExtendedPath(item.source);
    const std::wstring dstExt = PathUtils::ToExtendedPath(item.destination);

    // Same-volume Move of a directory that is empty on disk: a single rename is exact and
    // instant (DESIGN 7.4). The on-disk emptiness check makes the fast path safe even when the
    // caller supplied only a partial item list (P2-27). Non-empty trees are copied per file
    // and their source directories removed bottom-up by FinalizeDirectoryMoves() (P1-3).
    if (item.kind == JobKind::Move && m_leafDirectoryIds.count(item.id) != 0 &&
        PathUtils::IsSameVolume(item.source, item.destination) &&
        !PathUtils::DirectoryExists(item.destination) &&
        IsDirectoryEmpty(item.source)) {
        if (MoveFileExW(srcExt.c_str(), dstExt.c_str(), 0)) {
            item.state = ItemState::Done;
            m_completedFiles.fetch_add(1);
            NotifyItemStatus(item);
            return;
        }
        // Fall through: copy the directory and delete the source via FinalizeDirectoryMoves().
    }

    if (!PathUtils::EnsureDirectoryExists(item.destination)) {
        const DWORD createError = GetLastError();
        item.state = ItemState::Failed;
        item.errorCode = createError;
        item.errorMessage = L"Could not create destination directory: " +
                            FormatErrorMessage(createError);
        m_failedFiles.fetch_add(1);
        NotifyItemStatus(item);
        return;
    }

    // Record the source directory only after the destination exists: a failed directory Move
    // must never delete the source (P2-28).
    if (item.kind == JobKind::Move) {
        std::lock_guard<std::mutex> lock(m_dirMoveMutex);
        m_pendingDirectoryMoves.push_back(item);
    }

    if (m_options.preserveTimestamps) {
        MetadataHandler::CopyTimestamps(item.source, item.destination);
    }
    if (m_options.preserveAttributes) {
        MetadataHandler::CopyAttributes(item.source, item.destination);
    }

    item.state = ItemState::Done;
    m_completedFiles.fetch_add(1);
    NotifyItemStatus(item);
}

void CopyEngine::ProcessFileItem(JobItem& item, std::vector<uint8_t>& buffer) {
    item.state = ItemState::Copying;
    NotifyItemStatus(item);

    // 1. Same-file check
    if (PathUtils::IsSamePath(item.source, item.destination)) {
        item.state = ItemState::Failed;
        item.errorCode = ERROR_SHARING_VIOLATION;
        item.errorMessage = L"Source and destination refer to the same file";
        m_failedFiles.fetch_add(1);
        NotifyItemStatus(item);
        return;
    }

    // 2. Conflict resolution
    if (PathUtils::FileExists(item.destination)) {
        ConflictCallback conflictCb;
        {
            std::lock_guard<std::mutex> lock(m_callbackMutex);
            conflictCb = m_conflictCallback;
        }

        if (conflictCb) {
            m_stateMachine.TransitionTo(EngineState::ConflictWait);
        }

        // A throwing conflict callback resolves to Skip inside the helper (never Overwrite).
        ConflictCallback safeConflictCb;
        if (conflictCb) {
            safeConflictCb = [conflictCb](const JobItem& conflictItem,
                                          const std::wstring& existingDestination) {
                return SafeInvokeConflict(conflictCb, conflictItem, existingDestination);
            };
        }

        ConflictResolution res =
            ConflictResolver::ResolveConflict(item, m_options.conflict, safeConflictCb);

        if (conflictCb) {
            m_stateMachine.TransitionTo(m_isPaused.load() ? EngineState::Paused : EngineState::Copying);
        }

        if (res == ConflictResolution::Skip) {
            item.state = ItemState::Skipped;
            m_skippedFiles.fetch_add(1);
            NotifyItemStatus(item);
            return;
        } else if (res == ConflictResolution::Cancel) {
            Cancel();
            item.state = ItemState::Cancelled;
            NotifyItemStatus(item);
            return;
        }
        // Deliberately no ClearReadOnly() here: clearing happens only immediately before an
        // operation that actually writes the destination, so a failed attempt cannot lose the
        // old destination's read-only bit (P2-26).
    }

    // Ensure target folder exists
    PathUtils::EnsureDirectoryExists(PathUtils::GetParentDirectory(item.destination));

    std::wstring srcExt = PathUtils::ToExtendedPath(item.source);
    std::wstring dstExt = PathUtils::ToExtendedPath(item.destination);

    // 3. Move optimization: same-volume fast rename. MOVEFILE_COPY_ALLOWED is deliberately
    // not passed: the volume check already passed, and an internal cross-volume copy inside
    // the "instant rename" branch would be invisible to progress/cancel/verify (P2-17).
    if (item.kind == JobKind::Move && PathUtils::IsSameVolume(item.source, item.destination)) {
        const bool destinationExisted = PathUtils::FileExists(item.destination);
        DWORD destinationAttributes = INVALID_FILE_ATTRIBUTES;
        if (destinationExisted) {
            destinationAttributes = MetadataHandler::GetAttributes(item.destination);
            // Renaming onto a read-only file needs the attribute cleared first.
            MetadataHandler::ClearReadOnly(item.destination);
        }
        if (MoveFileExW(srcExt.c_str(), dstExt.c_str(), MOVEFILE_REPLACE_EXISTING)) {
            const uint64_t actualSize = PathUtils::GetFileSize(item.destination);
            item.bytesTransferred = actualSize;
            item.state = ItemState::Done;
            m_completedBytes.fetch_add(actualSize);
            m_completedFiles.fetch_add(1);
            NotifyItemStatus(item);
            TriggerProgressUpdate(false, item.id, PathUtils::GetFileName(item.source), actualSize, actualSize);
            return;
        }
        // The rename failed: restore the old attribute state before the streaming fallback
        // (it clears read-only again only immediately before its own write, P2-37).
        if (destinationExisted && destinationAttributes != INVALID_FILE_ATTRIBUTES) {
            MetadataHandler::SetAttributes(item.destination, destinationAttributes);
        }
        // If MoveFileEx fails, fall back to streaming copy + source deletion
    }

    // 4. Small-file fast path
    if (item.size <= m_options.smallFileBytes && item.kind == JobKind::Copy && !m_options.verify) {
        if (ExecuteSmallFileCopy(item, srcExt, dstExt)) {
            return;
        }
    }

    // 5. Streaming copy
    ExecuteStreamingCopy(item, srcExt, dstExt, buffer);
}

DWORD CALLBACK CopyEngine::CopyProgressCallbackStub(
    LARGE_INTEGER /*TotalFileSize*/,
    LARGE_INTEGER /*TotalBytesTransferred*/,
    LARGE_INTEGER /*StreamSize*/,
    LARGE_INTEGER /*StreamBytesTransferred*/,
    DWORD /*dwStreamNumber*/,
    DWORD /*dwCallbackReason*/,
    HANDLE /*hSourceFile*/,
    HANDLE /*hDestinationFile*/,
    LPVOID lpData
) {
    CopyEngine* engine = static_cast<CopyEngine*>(lpData);
    if (!engine || engine->IsCancelled()) {
        return PROGRESS_CANCEL;
    }
    return PROGRESS_CONTINUE;
}

bool CopyEngine::ExecuteSmallFileCopy(
    JobItem& item,
    const std::wstring& srcExt,
    const std::wstring& dstExt
) {
    // Copy into a sibling staging file and only replace the destination after CopyFileEx
    // fully succeeded. On failure the staging file is removed and a PRE-EXISTING
    // destination is left completely untouched, so a locked/missing source can no longer
    // destroy the user's existing file (P1-1). The staging name is unique per process and
    // per copy, so parallel engines/copies cannot collide (P2-24).
    const std::wstring stagingExt = MakeStagingPath(dstExt);
    const bool destinationExisted = PathUtils::FileExists(item.destination);
    DWORD destinationAttributes = INVALID_FILE_ATTRIBUTES;
    if (destinationExisted) {
        destinationAttributes = MetadataHandler::GetAttributes(item.destination);
    }

    BOOL cancel = FALSE;
    BOOL ok = CopyFileExW(
        srcExt.c_str(),
        stagingExt.c_str(),
        &CopyEngine::CopyProgressCallbackStub,
        this,
        &cancel,
        0
    );
    DWORD copyError = ok ? ERROR_SUCCESS : GetLastError();

    // P2-25(a): creating the staging file needs create-file permission in the destination
    // directory. If that is denied but the existing destination itself is writable, fall back
    // to the historical direct overwrite. Trade-off: the all-or-nothing guarantee is lost for
    // this rare case; it is the same behaviour the engine had before P1-1.
    if (!ok && copyError == ERROR_ACCESS_DENIED && destinationExisted) {
        RemoveStagingFile(stagingExt);
        MetadataHandler::ClearReadOnly(item.destination);
        ok = CopyFileExW(
            srcExt.c_str(),
            dstExt.c_str(),
            &CopyEngine::CopyProgressCallbackStub,
            this,
            &cancel,
            0
        );
        copyError = ok ? ERROR_SUCCESS : GetLastError();
    }

    if (!ok) {
        const bool stagingRemoved = RemoveStagingFile(stagingExt);
        ClassifyFailure(item, copyError, FormatErrorMessage(copyError));
        if (!stagingRemoved) {
            // Never silently ignore a failed staging delete (P2-24).
            item.errorMessage += L" [staging file could not be removed: " + stagingExt + L"]";
        }
        if (destinationExisted) {
            // The destination was not modified by the staging copy; restore its attributes so
            // a failed attempt cannot lose e.g. the read-only bit, even when a cancel is
            // pending (P2-26/P2-37).
            MetadataHandler::SetAttributes(item.destination, destinationAttributes);
        }
        NotifyItemStatus(item);
        return false;
    }

    // Clear the read-only bit only now, immediately before the successful replace (P2-26).
    if (destinationExisted) {
        MetadataHandler::ClearReadOnly(item.destination);
    }

    bool replaced = MoveFileExW(stagingExt.c_str(), dstExt.c_str(), MOVEFILE_REPLACE_EXISTING) != FALSE;
    DWORD replaceError = replaced ? ERROR_SUCCESS : GetLastError();

    if (!replaced &&
        (replaceError == ERROR_SHARING_VIOLATION || replaceError == ERROR_ACCESS_DENIED) &&
        destinationExisted) {
        // P2-25(b): a destination that another process opened without FILE_SHARE_DELETE cannot
        // be replaced by rename, but a direct overwrite can still succeed. The staging file is
        // a complete copy, so use it as the source for that fallback.
        BOOL fallbackCancel = FALSE;
        replaced = CopyFileExW(stagingExt.c_str(), dstExt.c_str(), nullptr, nullptr,
                               &fallbackCancel, 0) != FALSE;
        if (!replaced) {
            replaceError = GetLastError();
        }
    }

    if (!replaced) {
        const bool stagingRemoved = RemoveStagingFile(stagingExt);
        ClassifyFailure(item, replaceError, FormatErrorMessage(replaceError));
        if (!stagingRemoved) {
            item.errorMessage += L" [staging file could not be removed: " + stagingExt + L"]";
        }
        if (destinationExisted) {
            MetadataHandler::SetAttributes(item.destination, destinationAttributes);
        }
        NotifyItemStatus(item);
        return false;
    }

    if (!RemoveStagingFile(stagingExt)) {
        // The copy itself succeeded (e.g. the fallback consumed the staging file); do not
        // silently ignore a leftover staging file (P2-24).
        item.errorMessage = L"Copied, but a staging file could not be removed: " + stagingExt;
    }

    // P2-25(c) KNOWN LIMITATION: replacing via rename does not carry destination-only extended
    // state (EFS encryption, NTFS compression, sparse/pinned attributes) to the new file.
    // Source attributes/timestamps/ACL are restored below as DESIGN.md §8 requires.
    if (m_options.preserveTimestamps) {
        MetadataHandler::CopyTimestamps(item.source, item.destination);
    }
    if (m_options.preserveAttributes) {
        MetadataHandler::CopyAttributes(item.source, item.destination);
    }
    if (m_options.preserveAcl) {
        MetadataHandler::CopySecurityInfo(item.source, item.destination, true, m_options.preserveOwner);
    }

    // Count the real destination size instead of the (possibly stale) snapshot item.size
    // and always verify the final size (DESIGN 7.7, P2-18).
    const uint64_t actualSize = PathUtils::GetFileSize(item.destination);
    item.bytesTransferred = actualSize;
    item.state = ItemState::Done;
    m_completedBytes.fetch_add(actualSize);
    m_completedFiles.fetch_add(1);
    RecordSpeedSample(actualSize);

    NotifyItemStatus(item);
    TriggerProgressUpdate(false, item.id, PathUtils::GetFileName(item.source), actualSize, actualSize);
    return true;
}

bool CopyEngine::ExecuteStreamingCopy(
    JobItem& item,
    const std::wstring& srcExt,
    const std::wstring& dstExt,
    std::vector<uint8_t>& buffer
) {
    // Open source with retries for transient locks
    ScopedHandle hSrc;
    DWORD lastErr = 0;
    for (int retry = 0; retry <= m_options.retryCount; ++retry) {
        hSrc.Reset(CreateFileW(
            srcExt.c_str(),
            GENERIC_READ,
            FILE_SHARE_READ,
            nullptr,
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            nullptr
        ));

        if (hSrc.IsValid()) {
            break;
        }
        lastErr = GetLastError();
        if (retry < m_options.retryCount) {
            Sleep(m_options.retryDelayMs);
        }
    }

    if (!hSrc.IsValid()) {
        // ERROR_OPERATION_ABORTED (a cancelled CreateFile on a network path) and a pending
        // Cancel() are Cancelled, not Failed (P2-22).
        ClassifyFailure(item, lastErr, FormatErrorMessage(lastErr));
        NotifyItemStatus(item);
        return false;
    }

    // The streaming path truncates the destination in place, so a read-only destination has to
    // be cleared immediately before opening it for write (P2-26). Remember the old attributes
    // so a failed open cannot lose them (P2-37).
    DWORD destinationAttributes = INVALID_FILE_ATTRIBUTES;
    if (PathUtils::FileExists(item.destination)) {
        destinationAttributes = MetadataHandler::GetAttributes(item.destination);
        MetadataHandler::ClearReadOnly(item.destination);
    }

    // Open destination
    ScopedHandle hDst(CreateFileW(
        dstExt.c_str(),
        GENERIC_WRITE,
        0,
        nullptr,
        CREATE_ALWAYS,
        FILE_FLAG_SEQUENTIAL_SCAN,
        nullptr
    ));

    if (!hDst.IsValid()) {
        const DWORD err = GetLastError();
        if (destinationAttributes != INVALID_FILE_ATTRIBUTES) {
            // Nothing was written yet; restore the old read-only/attribute state (P2-37).
            MetadataHandler::SetAttributes(item.destination, destinationAttributes);
        }
        ClassifyFailure(item, err, FormatErrorMessage(err));
        NotifyItemStatus(item);
        return false;
    }

    // Pre-allocate the destination when the snapshot size is known. If pre-allocation fails
    // for any reason other than a full disk, rewind and continue WITHOUT pre-allocation:
    // leaving the file pointer at the end would persist a zero-filled prefix (P2-1).
    if (item.size > 0) {
        LARGE_INTEGER liSize;
        liSize.QuadPart = static_cast<LONGLONG>(item.size);
        if (SetFilePointerEx(hDst.Get(), liSize, nullptr, FILE_BEGIN) &&
            SetEndOfFile(hDst.Get())) {
            // Pre-allocated; the data must still be written from offset 0.
        } else {
            const DWORD err = GetLastError();
            if (err == ERROR_DISK_FULL) {
                hDst.Reset();
                const bool destinationRemoved = RemovePartialDestination(dstExt);
                ClassifyFailure(item, err, L"Disk is full");
                if (!destinationRemoved) {
                    item.errorMessage += L" [partial destination could not be removed: " +
                                         dstExt + L"]";
                }
                NotifyItemStatus(item);
                return false;
            }
            // Any other pre-allocation failure: rewind and continue without pre-allocation
            // instead of leaving the file pointer at EOF (P2-1).
        }
        LARGE_INTEGER zero{};
        if (!SetFilePointerEx(hDst.Get(), zero, nullptr, FILE_BEGIN)) {
            const DWORD err = GetLastError();
            hDst.Reset();
            const bool destinationRemoved = RemovePartialDestination(dstExt);
            ClassifyFailure(item, err, FormatErrorMessage(err));
            if (!destinationRemoved) {
                item.errorMessage += L" [partial destination could not be removed: " +
                                     dstExt + L"]";
            }
            NotifyItemStatus(item);
            return false;
        }
    }

    bool success = true;
    DWORD transferError = 0;
    bool pausedNotified = false;
    uint64_t bytesCopied = 0;

    while (true) {
        // Honor pause/resume and cancel before every chunk; emits per-item
        // Paused/Copying transitions (P2-13) and never busy-spins (P2-14).
        WaitIfPaused(item, pausedNotified);

        if (m_cancelRequested.load()) {
            success = false;
            break;
        }

        DWORD bytesRead = 0;
        if (!ReadFile(hSrc.Get(), buffer.data(), static_cast<DWORD>(buffer.size()), &bytesRead, nullptr)) {
            transferError = GetLastError();
            success = false;
            break;
        }

        if (bytesRead == 0) {
            // EOF reached
            break;
        }

        DWORD bytesWritten = 0;
        if (!WriteFile(hDst.Get(), buffer.data(), bytesRead, &bytesWritten, nullptr) || bytesWritten != bytesRead) {
            transferError = GetLastError();
            success = false;
            break;
        }

        bytesCopied += bytesWritten;
        item.bytesTransferred += bytesWritten;
        m_completedBytes.fetch_add(bytesWritten);
        RecordSpeedSample(bytesWritten);
        TriggerProgressUpdate(false, item.id, PathUtils::GetFileName(item.source), item.bytesTransferred, item.size);
    }

    // The destination was pre-extended to item.size, but the metadata size can be stale
    // (source grew/shrank, directory snapshot raced the copy, ...). Truncate the file to
    // the number of bytes actually written so the destination contents and size match the
    // source instead of staying zero-padded (P0-3, DESIGN.md §7.7 final size check).
    if (success) {
        LARGE_INTEGER finalSize;
        finalSize.QuadPart = static_cast<LONGLONG>(item.bytesTransferred);
        if (!SetFilePointerEx(hDst.Get(), finalSize, nullptr, FILE_BEGIN) ||
            !SetEndOfFile(hDst.Get())) {
            transferError = GetLastError();
            success = false;
        }
    }

    // Close file handles before metadata or deletion
    hSrc.Reset();
    hDst.Reset();

    if (!success) {
        // Bytes written into a partial file that is about to be deleted must not count as
        // completed progress (P2-7).
        if (bytesCopied > 0) {
            m_completedBytes.fetch_sub(bytesCopied);
        }
        const bool destinationRemoved = RemovePartialDestination(dstExt);

        // Cancel-aborted ReadFile/WriteFile (ERROR_OPERATION_ABORTED) is Cancelled, not
        // Failed (P2-22).
        ClassifyFailure(item, transferError, FormatErrorMessage(transferError));
        if (!destinationRemoved) {
            // Never silently ignore a failed partial-file cleanup (P2-36).
            item.errorMessage += L" [partial destination could not be removed: " +
                                 dstExt + L"]";
        }
        NotifyItemStatus(item);
        return false;
    }

    // Verification check (P2-38: mismatch records ERROR_CRC, not 0; P2-36: cleanup failures
    // are surfaced).
    if (m_options.verify && !VerifyCopiedFile(item, item.source, item.destination)) {
        if (bytesCopied > 0) {
            m_completedBytes.fetch_sub(bytesCopied);
        }
        const bool destinationRemoved = RemovePartialDestination(dstExt);
        if (!destinationRemoved) {
            item.errorMessage += L" [partial destination could not be removed: " +
                                 dstExt + L"]";
        }
        NotifyItemStatus(item);
        return false;
    }

    // Metadata preservation
    if (m_options.preserveTimestamps) {
        MetadataHandler::CopyTimestamps(item.source, item.destination);
    }
    if (m_options.preserveAttributes) {
        MetadataHandler::CopyAttributes(item.source, item.destination);
    }
    if (m_options.preserveAcl) {
        MetadataHandler::CopySecurityInfo(item.source, item.destination, true, m_options.preserveOwner);
    }

    // Cross-volume / fallback Move: delete the source, retrying once after clearing a
    // read-only attribute. If the source still cannot be deleted the item is reported
    // Failed instead of Done (the destination is complete and kept; P1-2).
    if (item.kind == JobKind::Move) {
        DWORD deleteError = 0;
        if (!DeleteFileW(srcExt.c_str())) {
            deleteError = GetLastError();
            const DWORD srcAttrs = GetFileAttributesW(srcExt.c_str());
            if (srcAttrs != INVALID_FILE_ATTRIBUTES &&
                (srcAttrs & FILE_ATTRIBUTE_READONLY) != 0) {
                SetFileAttributesW(srcExt.c_str(),
                                   srcAttrs & ~static_cast<DWORD>(FILE_ATTRIBUTE_READONLY));
                if (!DeleteFileW(srcExt.c_str())) {
                    deleteError = GetLastError();
                } else {
                    deleteError = 0;
                }
            }
        }
        if (deleteError != 0) {
            ClassifyFailure(item, deleteError,
                            L"Copied, but the source could not be deleted: " +
                                FormatErrorMessage(deleteError));
            NotifyItemStatus(item);
            return false;
        }
    }

    item.state = ItemState::Done;
    m_completedFiles.fetch_add(1);

    NotifyItemStatus(item);
    TriggerProgressUpdate(false, item.id, PathUtils::GetFileName(item.source), item.bytesTransferred, item.size);
    return true;
}

bool CopyEngine::VerifyFileChecksum(const std::wstring& srcPath, const std::wstring& dstPath,
                                   DWORD& errorCode) {
    // Returns ERROR_SUCCESS on success, ERROR_CRC on a genuine hash mismatch and the actual
    // Win32 error when the verification I/O itself failed (open/read/hash), so callers can
    // distinguish "different content" from "could not verify" (P2-43).
    auto computeSha256 = [](const std::wstring& filePath, std::vector<uint8_t>& outHash) -> DWORD {
        BCRYPT_ALG_HANDLE hAlg = nullptr;
        if (!BCRYPT_SUCCESS(BCryptOpenAlgorithmProvider(&hAlg, BCRYPT_SHA256_ALGORITHM, nullptr, 0))) {
            return ERROR_FUNCTION_FAILED;
        }

        BCRYPT_HASH_HANDLE hHash = nullptr;
        if (!BCRYPT_SUCCESS(BCryptCreateHash(hAlg, &hHash, nullptr, 0, nullptr, 0, 0))) {
            BCryptCloseAlgorithmProvider(hAlg, 0);
            return ERROR_FUNCTION_FAILED;
        }

        std::wstring ext = PathUtils::ToExtendedPath(filePath);
        ScopedHandle fileHandle(CreateFileW(
            ext.c_str(),
            GENERIC_READ,
            FILE_SHARE_READ,
            nullptr,
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            nullptr
        ));

        if (!fileHandle.IsValid()) {
            const DWORD openError = GetLastError();
            BCryptDestroyHash(hHash);
            BCryptCloseAlgorithmProvider(hAlg, 0);
            return openError != ERROR_SUCCESS ? openError : ERROR_OPEN_FAILED;
        }

        std::vector<uint8_t> buffer(64 * 1024);
        DWORD failure = ERROR_SUCCESS;

        for (;;) {
            DWORD bytesRead = 0;
            if (!ReadFile(fileHandle.Get(), buffer.data(),
                          static_cast<DWORD>(buffer.size()), &bytesRead, nullptr)) {
                failure = GetLastError();
                if (failure == ERROR_SUCCESS) {
                    failure = ERROR_READ_FAULT;
                }
                break;
            }
            if (bytesRead == 0) {
                break;
            }
            if (!BCRYPT_SUCCESS(BCryptHashData(hHash, buffer.data(), bytesRead, 0))) {
                failure = ERROR_FUNCTION_FAILED;
                break;
            }
        }

        if (failure == ERROR_SUCCESS) {
            outHash.resize(32);
            if (!BCRYPT_SUCCESS(BCryptFinishHash(hHash, outHash.data(),
                                                 static_cast<ULONG>(outHash.size()), 0))) {
                failure = ERROR_FUNCTION_FAILED;
            }
        }

        BCryptDestroyHash(hHash);
        BCryptCloseAlgorithmProvider(hAlg, 0);
        return failure;
    };

    std::vector<uint8_t> srcHash;
    std::vector<uint8_t> dstHash;

    errorCode = computeSha256(srcPath, srcHash);
    if (errorCode != ERROR_SUCCESS) {
        return false;
    }
    errorCode = computeSha256(dstPath, dstHash);
    if (errorCode != ERROR_SUCCESS) {
        return false;
    }

    if (srcHash != dstHash) {
        errorCode = ERROR_CRC; // genuine content mismatch
        return false;
    }

    errorCode = ERROR_SUCCESS;
    return true;
}

void CopyEngine::RecordSpeedSample(uint64_t bytesTransferred) {
    auto now = std::chrono::steady_clock::now();
    std::lock_guard<std::mutex> lock(m_speedMutex);
    m_speedSamples.push_back({ now, bytesTransferred });

    // Prune samples older than 1 second
    while (!m_speedSamples.empty()) {
        auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(now - m_speedSamples.front().time).count();
        if (elapsed > 1000) {
            m_speedSamples.pop_front();
        } else {
            break;
        }
    }
}

void CopyEngine::CalculateSpeedAndEta(double& speedBps, double& etaSeconds) const {
    speedBps = 0.0;
    etaSeconds = -1.0;

    uint64_t totalBytesInWindow = 0;
    std::chrono::steady_clock::time_point oldestTime;
    std::chrono::steady_clock::time_point newestTime;

    {
        std::lock_guard<std::mutex> lock(m_speedMutex);
        if (m_speedSamples.empty()) {
            return;
        }

        oldestTime = m_speedSamples.front().time;
        newestTime = m_speedSamples.back().time;

        for (const auto& sample : m_speedSamples) {
            totalBytesInWindow += sample.bytes;
        }
    }

    auto now = std::chrono::steady_clock::now();
    auto elapsedMs = std::chrono::duration_cast<std::chrono::milliseconds>(now - oldestTime).count();
    if (elapsedMs < 100) {
        elapsedMs = 100; // minimum sampling duration to avoid division by zero or huge spikes
    }

    speedBps = (static_cast<double>(totalBytesInWindow) * 1000.0) / static_cast<double>(elapsedMs);

    uint64_t total = m_totalBytes.load();
    uint64_t completed = m_completedBytes.load();
    if (total > completed && speedBps > 1.0) {
        etaSeconds = static_cast<double>(total - completed) / speedBps;
    }
}

void CopyEngine::TriggerProgressUpdate(
    bool force,
    uint64_t currentFileId,
    const std::wstring& currentFileName,
    uint64_t currentFileBytes,
    uint64_t currentFileSize
) {
    if (!force) {
        const auto now = std::chrono::steady_clock::now();
        const int64_t nowNs = std::chrono::duration_cast<std::chrono::nanoseconds>(
            now.time_since_epoch()).count();
        // Atomic relaxed load/store: this is a best-effort throttle, not a synchronisation
        // point, but it must not race between workers (P0-2).
        const int64_t lastNs = m_lastProgressReportTimeNs.load(std::memory_order_relaxed);
        if (nowNs - lastNs < kProgressThrottleNs) {
            return;
        }
        bool expected = false;
        if (!m_isReportingProgress.compare_exchange_strong(expected, true, std::memory_order_acq_rel)) {
            return;
        }
        m_lastProgressReportTimeNs.store(nowNs, std::memory_order_relaxed);
    }

    CopyProgress progress;
    progress.totalFiles = m_totalFiles.load();
    progress.completedFiles = m_completedFiles.load();
    progress.failedFiles = m_failedFiles.load();
    progress.skippedFiles = m_skippedFiles.load();
    progress.totalBytes = m_totalBytes.load();
    progress.completedBytes = m_completedBytes.load();
    CalculateSpeedAndEta(progress.currentSpeedBps, progress.etaSeconds);
    progress.currentFileId = currentFileId;
    progress.currentFileName = currentFileName;
    progress.currentFileBytes = currentFileBytes;
    progress.currentFileSize = currentFileSize;

    ProgressCallback cb;
    {
        std::lock_guard<std::mutex> lock(m_callbackMutex);
        cb = m_progressCallback;
    }

    // Swallowed exceptions keep the m_isReportingProgress reset below reachable (P2-3).
    SafeInvokeProgress(cb, progress);

    if (!force) {
        m_isReportingProgress.store(false);
    }
}

} // namespace supercopy
