#include "catch.hpp"
#include "core/JobQueue.h"

#include <atomic>
#include <chrono>
#include <future>
#include <vector>

using namespace supercopy;

static JobItem MakeQueueItem(uint64_t id) {
    JobItem item;
    item.id = id;
    item.size = id * 100;
    item.source = L"source_" + std::to_wstring(id);
    item.destination = L"dest_" + std::to_wstring(id);
    return item;
}

TEST_CASE("JobQueue Push/Pop basics", "[JobQueue]") {
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    queue.Push(MakeQueueItem(1));
    REQUIRE(queue.Size() == 1);

    JobItem out;
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 1);
    REQUIRE(queue.IsEmpty());
}

TEST_CASE("JobQueue Pop blocks until sealed, then reports completion", "[JobQueue]") {
    // P0-1 regression: idle workers must never block forever once the run is sealed.
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    auto future = std::async(std::launch::async, [&queue, &cancel]() {
        JobItem out;
        return queue.Pop(out, cancel);
    });

    // Not sealed and empty: Pop must not return yet.
    REQUIRE(future.wait_for(std::chrono::milliseconds(30)) == std::future_status::timeout);
    REQUIRE_FALSE(queue.IsSealed());

    queue.Seal();
    REQUIRE(future.wait_for(std::chrono::seconds(5)) == std::future_status::ready);
    REQUIRE_FALSE(future.get());
}

TEST_CASE("JobQueue sealed queue drains then refuses", "[JobQueue]") {
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    queue.PushBatch({ MakeQueueItem(1), MakeQueueItem(2) });
    queue.Seal();

    JobItem out;
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 1);
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 2);
    REQUIRE_FALSE(queue.Pop(out, cancel));
}

TEST_CASE("JobQueue Clear resets sealed and shutdown for reuse", "[JobQueue]") {
    // P1-1 regression: Clear() must reset both flags so a new run can be queued.
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    queue.Push(MakeQueueItem(1));
    queue.Seal();
    queue.Shutdown();
    REQUIRE(queue.IsShutdown());
    REQUIRE(queue.IsSealed());

    queue.Clear();
    REQUIRE_FALSE(queue.IsShutdown());
    REQUIRE_FALSE(queue.IsSealed());
    REQUIRE(queue.IsEmpty());

    queue.Push(MakeQueueItem(2));
    queue.Seal();
    JobItem out;
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 2);
    REQUIRE_FALSE(queue.Pop(out, cancel));
}

TEST_CASE("JobQueue Reopen accepts new items after shutdown/seal", "[JobQueue]") {
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    queue.Push(MakeQueueItem(1));
    queue.Seal();
    queue.Reopen();
    REQUIRE_FALSE(queue.IsSealed());
    REQUIRE_FALSE(queue.IsShutdown());

    queue.Push(MakeQueueItem(2));
    JobItem out;
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 1);
    REQUIRE(queue.Pop(out, cancel));
    REQUIRE(out.id == 2);
}

TEST_CASE("JobQueue cancel flag aborts Pop even with pending items", "[JobQueue]") {
    JobQueue queue;
    std::atomic<bool> cancel{ false };

    queue.Push(MakeQueueItem(1));
    cancel.store(true);

    JobItem out;
    REQUIRE_FALSE(queue.Pop(out, cancel));
    REQUIRE(queue.Size() == 1);
}
