#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <deque>
#include <vector>
#include <mutex>
#include <condition_variable>
#include <atomic>
#include "JobItem.h"

namespace supercopy {

class JobQueue {
public:
    JobQueue();
    ~JobQueue();

    // Enqueue single item
    void Push(const JobItem& item);

    // Enqueue batch of items
    void PushBatch(const std::vector<JobItem>& items);

    // Pop item with condition variable wait, gracefully waking on cancel or shutdown.
    // Returns false when cancelled, shut down, OR when the queue is sealed (no more
    // producers) and has been fully drained. This is how idle workers learn that the
    // current run is finished instead of blocking forever.
    bool Pop(JobItem& outItem, const std::atomic<bool>& cancelFlag);

    // No more items will be pushed for this run: once the pending items drain, Pop()
    // returns false and worker threads exit. Idempotent.
    void Seal();

    // Re-opens a sealed/shut-down queue for the next run. Does not drop pending items.
    void Reopen();

    // Wakes all waiting threads and initiates shutdown
    void Shutdown();

    // Clears pending items and resets the sealed/shutdown state so the queue can be
    // reused for a new run (PushBatch -> Seal).
    void Clear();

    // Removes and returns every still-pending item. Used by the engine when a run is
    // cancelled so queued-but-unprocessed items can get a terminal status instead of being
    // dropped silently (P2-7). The sealed/shutdown flags are left untouched.
    void Drain(std::vector<JobItem>& outItems);

    // Size / status queries
    size_t Size() const;
    bool IsEmpty() const;
    uint64_t GetTotalBytes() const;
    bool IsShutdown() const;
    bool IsSealed() const;

private:
    mutable std::mutex m_mutex;
    std::condition_variable m_cv;
    std::deque<JobItem> m_queue;
    bool m_shutdown = false;
    bool m_sealed = false;
};

} // namespace supercopy
