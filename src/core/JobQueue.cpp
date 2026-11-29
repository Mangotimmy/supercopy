#include "JobQueue.h"

namespace supercopy {

JobQueue::JobQueue() : m_shutdown(false), m_sealed(false) {}

JobQueue::~JobQueue() {
    Shutdown();
}

void JobQueue::Push(const JobItem& item) {
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_queue.push_back(item);
    }
    m_cv.notify_one();
}

void JobQueue::PushBatch(const std::vector<JobItem>& items) {
    if (items.empty()) {
        return;
    }
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_queue.insert(m_queue.end(), items.begin(), items.end());
    }
    m_cv.notify_all();
}

bool JobQueue::Pop(JobItem& outItem, const std::atomic<bool>& cancelFlag) {
    std::unique_lock<std::mutex> lock(m_mutex);
    m_cv.wait(lock, [this, &cancelFlag]() {
        return !m_queue.empty() || m_shutdown || m_sealed || cancelFlag.load();
    });

    if (cancelFlag.load()) {
        return false;
    }

    if (m_shutdown) {
        return false;
    }

    if (m_queue.empty()) {
        // Sealed and drained: no more work will ever arrive for this run.
        return false;
    }

    outItem = std::move(m_queue.front());
    m_queue.pop_front();
    return true;
}

void JobQueue::Seal() {
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_sealed = true;
    }
    m_cv.notify_all();
}

void JobQueue::Reopen() {
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_sealed = false;
        m_shutdown = false;
    }
    m_cv.notify_all();
}

void JobQueue::Shutdown() {
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_shutdown = true;
    }
    m_cv.notify_all();
}

void JobQueue::Clear() {
    {
        std::lock_guard<std::mutex> lock(m_mutex);
        m_queue.clear();
        // Clear() marks the start of a fresh run: reset both the shutdown flag and the
        // sealed flag so Start -> Cancel -> Start does not silently copy nothing (P1-1).
        m_shutdown = false;
        m_sealed = false;
    }
    m_cv.notify_all();
}

size_t JobQueue::Size() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    return m_queue.size();
}

bool JobQueue::IsEmpty() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    return m_queue.empty();
}

uint64_t JobQueue::GetTotalBytes() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    uint64_t total = 0;
    for (const auto& item : m_queue) {
        total += item.size;
    }
    return total;
}

bool JobQueue::IsShutdown() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    return m_shutdown;
}

bool JobQueue::IsSealed() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    return m_sealed;
}

void JobQueue::Drain(std::vector<JobItem>& outItems) {
    std::lock_guard<std::mutex> lock(m_mutex);
    outItems.insert(outItems.end(), m_queue.begin(), m_queue.end());
    m_queue.clear();
}

} // namespace supercopy
