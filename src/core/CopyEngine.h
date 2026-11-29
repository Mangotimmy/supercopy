#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <vector>
#include <thread>
#include <mutex>
#include <atomic>
#include <deque>
#include <chrono>
#include <cstdint>
#include <condition_variable>
#include <functional>
#include <memory>
#include <string>
#include <unordered_set>
#include "Common.h"
#include "JobItem.h"
#include "JobQueue.h"
#include "StateMachineHarness.h"

namespace supercopy {

class CopyEngine {
public:
    CopyEngine();
    ~CopyEngine();

    // Enqueue jobs and start workers
    bool Start(const std::vector<JobItem>& items, const CopyOptions& options);

    // Pause all running copy operations
    void Pause();

    // Resume paused operations
    void Resume();

    // Cancel all operations and clean up partial files
    void Cancel();

    // Wait for all workers to complete (blocking join, legacy behaviour).
    // Threading contract: call this from the owner/UI thread, NEVER from inside a user
    // callback. Conflict (Ask) callbacks are invoked on worker threads and may themselves
    // need the owner thread to answer; blocking the owner in Wait() while a worker waits
    // for it would deadlock. Callbacks may also be invoked concurrently by several workers
    // (and by the owner thread for forced progress updates).*
    // * P1-5/P2-2: documented contract; the UI layer marshals callbacks with PostMessage.
    void Wait();

    // Bounded variant of Wait(): waits up to `timeout` for every worker to finish.
    // Returns true when the run finished (terminal state committed), false on timeout or when
    // called from a worker callback (not all workers could be joined, P2-29).
    // On timeout the run is still alive: call Cancel() and then Wait()/WaitFor() again.
    bool WaitFor(std::chrono::milliseconds timeout);

    // Status queries
    bool IsRunning() const;
    bool IsPaused() const;
    bool IsCancelled() const;
    EngineState GetState() const;
    CopyProgress GetProgress() const;

    // Callbacks
    void SetProgressCallback(ProgressCallback callback);
    void SetItemStatusCallback(ItemStatusCallback callback);
    void SetConflictCallback(ConflictCallback callback);
    void SetStateChangeCallback(StateChangeCallback callback);

private:
    // True when the calling thread is one of this engine's worker threads, i.e. we are inside
    // a user callback invoked by a worker. Wait()/WaitFor() must never try to join themselves.
    bool IsWorkerThread() const;

    // Joins every worker. Returns false when the caller is a worker thread (a thread cannot
    // join itself): the owner thread joins the remaining threads later (P2-29).
    bool JoinWorkers();

    // Aborts synchronous I/O currently in flight on every worker (CancelSynchronousIo).
    // Safe to call repeatedly; Cancel() and the cancel sweep in Wait()/WaitFor() use it.
    void AbortInFlightIO();

    // Joins every worker. While a cancel is pending it keeps aborting in-flight I/O until all
    // workers are observed stopped, so I/O that started after an earlier sweep cannot hang
    // Wait()/~CopyEngine (P2-23). Returns false when the caller is a worker thread (not all
    // workers could be joined) so Wait()/WaitFor() can take the early path explicitly (P2-29).
    bool JoinWorkersWithCancelSweep();

    // Rolls a partially created worker pool back to a reusable Idle engine. Workers block at
    // the start gate until the whole pool exists, so a failed Start has processed nothing: the
    // gate is opened in abort mode, the created workers are joined without touching the queue,
    // unpublished items get a terminal Cancelled status and every counter is reset (P2-33,
    // P2-39, P2-40).
    void RollbackFailedStart();

    // Removes a partial/failed streaming destination. Returns false if it could not be removed
    // (never silently ignored; P2-36).
    bool RemovePartialDestination(const std::wstring& dstExt);

    // Post-copy checksum verification for the streaming path. On mismatch (or an aborted
    // verification) the item is classified Failed with ERROR_CRC - or Cancelled when a cancel
    // is pending - and false is returned (P2-38).
    bool VerifyCopiedFile(JobItem& item, const std::wstring& srcPath, const std::wstring& dstPath);

    // Commits the terminal state, finalizes directory Moves and posts a forced progress
    // update. Only valid once every worker has been joined.
    void CommitCompletion();

    // Best-effort removal of a staging copy. Returns false when the file could not be removed
    // (the caller must surface that, it is never silently ignored; P2-24).
    bool RemoveStagingFile(const std::wstring& stagingExt);

    // Turns a failed operation into either Cancelled (pending Cancel()/ERROR_OPERATION_ABORTED)
    // or Failed (counts m_failedFiles). Returns true when the item was classified Cancelled
    // (P2-22).
    bool ClassifyFailure(JobItem& item, DWORD errorCode, const std::wstring& failureMessage);

    void WorkerThreadLoop(int workerId);
    void ProcessItem(JobItem& item, std::vector<uint8_t>& buffer);
    void ProcessDirectoryItem(JobItem& item);
    void ProcessFileItem(JobItem& item, std::vector<uint8_t>& buffer);

    // Invokes the item-status callback (copy taken under the callback mutex, invoked without
    // holding any engine lock). Safe to call from worker threads.
    void NotifyItemStatus(const JobItem& item);

    // Blocks the calling worker while the engine is paused, emitting item-level
    // Paused/Copying transitions through the item-status callback (DESIGN 14, P2-13).
    void WaitIfPaused(JobItem& item, bool& pausedNotified);

    // Removes the source directories of directory Move items, deepest first (P1-3). Checks
    // RemoveDirectoryW: when a source directory cannot be removed the Move did not really
    // happen, so the item is re-reported as Failed instead of leaving a silent Done (P2-28).
    // Idempotent; safe to call from the last worker and from Wait().
    void FinalizeDirectoryMoves();

    // Gives items still queued when a run is cancelled a terminal Cancelled status instead
    // of dropping them silently (P2-7). Idempotent.
    void MarkQueuedItemsCancelled();

    bool ExecuteStreamingCopy(
        JobItem& item,
        const std::wstring& srcExt,
        const std::wstring& dstExt,
        std::vector<uint8_t>& buffer
    );

    bool ExecuteSmallFileCopy(
        JobItem& item,
        const std::wstring& srcExt,
        const std::wstring& dstExt
    );

    // Compares SHA-256 hashes. On failure `errorCode` distinguishes a real hash mismatch
    // (ERROR_CRC) from a verification I/O failure (open/read/hash error, P2-43).
    bool VerifyFileChecksum(const std::wstring& srcPath, const std::wstring& dstPath,
                            DWORD& errorCode);

    void RecordSpeedSample(uint64_t bytesTransferred);
    void CalculateSpeedAndEta(double& speedBps, double& etaSeconds) const;
    void TriggerProgressUpdate(
        bool force = false,
        uint64_t currentFileId = 0,
        const std::wstring& currentFileName = L"",
        uint64_t currentFileBytes = 0,
        uint64_t currentFileSize = 0
    );

    static DWORD CALLBACK CopyProgressCallbackStub(
        LARGE_INTEGER TotalFileSize,
        LARGE_INTEGER TotalBytesTransferred,
        LARGE_INTEGER StreamSize,
        LARGE_INTEGER StreamBytesTransferred,
        DWORD dwStreamNumber,
        DWORD dwCallbackReason,
        HANDLE hSourceFile,
        HANDLE hDestinationFile,
        LPVOID lpData
    );

private:
    StateMachineHarness m_stateMachine;
    JobQueue m_queue;
    CopyOptions m_options;
    std::vector<std::thread> m_workers;

    ScopedHandle m_pauseEvent; // Manual-reset event: signaled = running, non-signaled = paused
    std::atomic<bool> m_cancelRequested{false};
    std::atomic<bool> m_isPaused{false};
    std::atomic<bool> m_isRunning{false};

    // Two-phase start gate (P2-39/P2-40): workers wait on this manual-reset event before their
    // first Pop(); Start() opens it only after every thread exists and the queue is sealed.
    // On a failed Start it is opened in abort mode (m_startGateOpen == false) so the created
    // workers exit without ever touching the queue/counters/callbacks.
    ScopedHandle m_startGateEvent;
    std::atomic<bool> m_startGateOpen{false};

    // Workers currently in the exit/completion phase. The cancel sweep keeps running while
    // this is non-zero so a hung RemoveDirectoryW in FinalizeDirectoryMoves stays abortable
    // (P2-41), while chunk I/O is already finished at that point.
    std::atomic<int> m_completionPending{0};

    // Atomic progress counters
    std::atomic<uint64_t> m_totalFiles{0};
    std::atomic<uint64_t> m_completedFiles{0};
    std::atomic<uint64_t> m_failedFiles{0};
    std::atomic<uint64_t> m_skippedFiles{0};
    std::atomic<uint64_t> m_totalBytes{0};
    std::atomic<uint64_t> m_completedBytes{0};

    // Active workers counter
    std::atomic<int> m_activeWorkers{0};

    // Signalled when the last worker exits; used by WaitFor() (P1-5).
    std::mutex m_workerCompletionMutex;
    std::condition_variable m_workerCompletionCv;

    // Duplicated worker thread handles so Cancel() can abort blocking synchronous I/O with
    // CancelSynchronousIo (dead SMB/cloud mounts must not hang Wait()/destructor, P1-5).
    std::mutex m_workerHandlesMutex;
    std::vector<HANDLE> m_workerHandles;

    // Directory Move items whose source tree must be removed bottom-up after all children;
    // kept as JobItem copies so a failed removal can be re-reported as Failed (P2-28).
    std::mutex m_dirMoveMutex;
    std::vector<JobItem> m_pendingDirectoryMoves;

    // Directory items with no other job item inside them (same-volume rename fast path).
    std::unordered_set<uint64_t> m_leafDirectoryIds;

    // Throttled progress reporting (<= 20 Hz).
    // m_lastProgressReportTimeNs is atomic because every worker thread evaluates the
    // throttle concurrently; a plain time_point here was a data race (P0-2).
    std::atomic<bool> m_isReportingProgress{false};
    std::atomic<int64_t> m_lastProgressReportTimeNs{0};

    // Rolling speed tracking
    struct SpeedSample {
        std::chrono::steady_clock::time_point time;
        uint64_t bytes;
    };
    mutable std::mutex m_speedMutex;
    std::deque<SpeedSample> m_speedSamples;

    // Callbacks
    mutable std::mutex m_callbackMutex;
    ProgressCallback m_progressCallback;
    ItemStatusCallback m_itemStatusCallback;
    ConflictCallback m_conflictCallback;

#ifdef SUPERCOPY_TEST_HOOKS
    // Test-only injection seam: when >= 0, Start() fails after that many successfully created
    // worker threads so the partial-creation rollback is testable deterministically (P2-33).
    // Compiled only into the test core library, never into the production binary (P2-42).
    static std::atomic<int> s_testFailWorkerCreationAfter;

    friend struct CopyEngineTestPeer;
#endif
};

} // namespace supercopy
