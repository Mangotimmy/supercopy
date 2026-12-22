//! Thread-safe job queue — port of `src/core/JobQueue.cpp`.
//!
//! Contract: producers push items and call [`JobQueue::seal`] once no more items will arrive.
//! Workers call [`JobQueue::pop`] until it returns `None` (sealed and drained, cancelled or shut
//! down). `JobQueue` is UI-free and owns no threads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

use crate::core::types::JobItem;

/// Internal state guarded by one mutex so `pop` can wait on the condition variable atomically.
#[derive(Debug, Default)]
struct QueueState {
    items: VecDeque<JobItem>,
    shutdown: bool,
    sealed: bool,
}

/// A multi-producer, multi-consumer queue for [`JobItem`]s.
#[derive(Debug, Default)]
pub struct JobQueue {
    state: Mutex<QueueState>,
    available: Condvar,
    producer_space: Condvar,
}

impl JobQueue {
    /// Creates an empty, open queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Locks the internal state, recovering from a poisoned mutex (the queue holds no invariant
    /// that a panicking worker could corrupt).
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Appends one item and wakes one waiting worker.
    ///
    /// Port of `JobQueue::Push`.
    pub fn push(&self, item: JobItem) {
        let mut state = self.lock();
        state.items.push_back(item);
        drop(state);
        self.available.notify_one();
    }

    /// Move a scheduled window into the queue without cloning paths.
    pub fn push_owned(&self, items: impl IntoIterator<Item = JobItem>) {
        let mut state = self.lock();
        state.items.extend(items);
        drop(state);
        self.available.notify_all();
    }

    /// A streaming producer is unique. Once space is granted only consumers can
    /// reduce occupancy before push_owned, except during terminal reconciliation.
    pub(crate) fn reserve_window(&self, size: usize, limit: usize) -> bool {
        let mut state = self.lock();
        while !state.shutdown && !state.sealed && state.items.len() + size > limit {
            state = self.producer_space.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        !state.shutdown && !state.sealed
    }

    /// Appends a batch and wakes every waiting worker.
    ///
    /// Port of `JobQueue::PushBatch`.
    pub fn push_batch(&self, items: &[JobItem]) {
        if items.is_empty() {
            return;
        }
        let mut state = self.lock();
        state.items.extend(items.iter().cloned());
        drop(state);
        self.available.notify_all();
    }

    /// Pops the next item, waiting for one to arrive. Returns `None` when the queue is cancelled,
    /// shut down, or sealed and drained (which is how idle workers end the run).
    ///
    /// Port of `JobQueue::Pop`: the wait predicate is `!empty || shutdown || sealed || cancel`;
    /// after waking, cancellation and shutdown win over pending items.
    pub fn pop(&self, cancel_flag: &AtomicBool) -> Option<JobItem> {
        let mut state = self.lock();
        loop {
            if !state.items.is_empty() || state.shutdown || state.sealed {
                break;
            }
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        if cancel_flag.load(Ordering::SeqCst) {
            return None;
        }
        if state.shutdown {
            return None;
        }
        if state.items.is_empty() {
            // Sealed and drained: no more work will ever arrive for this run.
            return None;
        }

        state.items.pop_front()
    }

    /// Pops up to `max_items` ready items in a single `Mutex` acquisition, waiting only when the
    /// queue is empty. Cuts lock traffic by `max_items`x on 100k+ small-file workloads.
    pub fn pop_batch(&self, max_items: usize, cancel_flag: &AtomicBool, out: &mut Vec<JobItem>) -> bool {
        out.clear();
        let cap = max_items.max(1);
        let mut state = self.lock();
        loop {
            if !state.items.is_empty() || state.shutdown || state.sealed {
                break;
            }
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        if cancel_flag.load(Ordering::SeqCst) || state.shutdown || state.items.is_empty() {
            return false;
        }

        for _ in 0..cap {
            if let Some(item) = state.items.pop_front() {
                let is_dir = item.is_directory;
                out.push(item);
                // Keep directory items solo so parallel workers don't reorder parent creation.
                if is_dir {
                    break;
                }
            } else {
                break;
            }
        }
        drop(state);
        self.producer_space.notify_one();
        !out.is_empty()
    }

    /// Non-blocking variant: returns the next item when one is already queued without consulting
    /// the cancellation/shutdown state (`None` when the queue is empty).
    pub fn try_pop(&self) -> Option<JobItem> {
        self.lock().items.pop_front()
    }

    /// Declares that no more items will be pushed for this run. Once pending items drain,
    /// [`JobQueue::pop`] returns `None`. Idempotent.
    ///
    /// Port of `JobQueue::Seal`.
    pub fn seal(&self) {
        let mut state = self.lock();
        state.sealed = true;
        drop(state);
        self.available.notify_all();
    }

    /// Re-opens a sealed/shut-down queue for the next run without dropping pending items.
    ///
    /// Port of `JobQueue::Reopen`.
    pub fn reopen(&self) {
        let mut state = self.lock();
        state.sealed = false;
        state.shutdown = false;
        drop(state);
        self.available.notify_all();
    }

    /// Wakes every waiter and initiates shutdown. Pending items remain readable until
    /// [`JobQueue::clear`]/[`JobQueue::drain`] consume them.
    ///
    /// Port of `JobQueue::Shutdown`.
    pub fn shutdown(&self) {
        let mut state = self.lock();
        state.shutdown = true;
        self.producer_space.notify_all();
        drop(state);
        self.available.notify_all();
    }

    /// Alias for [`JobQueue::shutdown`] matching the task contract's "close" wording.
    pub fn close(&self) {
        self.shutdown();
    }

    /// Drops pending items and resets the sealed/shutdown flags so the queue is reusable.
    ///
    /// Port of `JobQueue::Clear`.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.items.clear();
        state.shutdown = false;
        state.sealed = false;
        drop(state);
        self.available.notify_all();
    }

    /// Removes and returns every still-pending item, leaving the sealed/shutdown flags untouched.
    ///
    /// Port of `JobQueue::Drain`.
    pub fn drain(&self) -> Vec<JobItem> {
        let mut state = self.lock();
        state.items.drain(..).collect()
    }

    /// Number of pending items.
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    /// True when no items are pending.
    pub fn is_empty(&self) -> bool {
        self.lock().items.is_empty()
    }

    /// Sum of the pending item sizes (directories contribute their `size`, normally 0).
    ///
    /// Port of `JobQueue::GetTotalBytes`.
    pub fn total_bytes(&self) -> u64 {
        self.lock().items.iter().map(|item| item.size).sum()
    }

    /// True after [`JobQueue::shutdown`].
    pub fn is_shutdown(&self) -> bool {
        self.lock().shutdown
    }

    /// True after [`JobQueue::seal`] until [`JobQueue::reopen`]/[`JobQueue::clear`].
    pub fn is_sealed(&self) -> bool {
        self.lock().sealed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u64) -> JobItem {
        JobItem {
            id,
            size: id * 100,
            source: format!("source_{id}"),
            destination: format!("dest_{id}"),
            ..JobItem::default()
        }
    }

    #[test]
    fn push_pop_basics() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push(item(1));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(1));
        assert!(queue.is_empty());
    }

    #[test]
    fn pop_blocks_until_sealed_then_reports_completion() {
        let queue = JobQueue::new();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_worker = cancel.clone();
        let queue = std::sync::Arc::new(queue);
        let queue_worker = queue.clone();

        let handle = std::thread::spawn(move || queue_worker.pop(&cancel_worker));
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!handle.is_finished(), "pop must still be waiting");
        assert!(!queue.is_sealed());

        queue.seal();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(handle.is_finished(), "sealed pop must return");
        assert!(handle.join().expect("join").is_none());
    }

    #[test]
    fn sealed_queue_drains_then_refuses() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push_batch(&[item(1), item(2)]);
        queue.seal();
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(1));
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(2));
        assert!(queue.pop(&cancel).is_none());
    }

    #[test]
    fn clear_resets_sealed_and_shutdown_for_reuse() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push(item(1));
        queue.seal();
        queue.shutdown();
        assert!(queue.is_shutdown());
        assert!(queue.is_sealed());

        queue.clear();
        assert!(!queue.is_shutdown());
        assert!(!queue.is_sealed());
        assert!(queue.is_empty());

        queue.push(item(2));
        queue.seal();
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(2));
        assert!(queue.pop(&cancel).is_none());
    }

    #[test]
    fn reopen_accepts_items_after_shutdown_and_seal() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push(item(1));
        queue.seal();
        queue.reopen();
        assert!(!queue.is_sealed());
        assert!(!queue.is_shutdown());

        queue.push(item(2));
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(1));
        assert_eq!(queue.pop(&cancel).map(|value| value.id), Some(2));
    }

    #[test]
    fn cancel_aborts_pop_even_with_pending_items() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push(item(1));
        cancel.store(true, Ordering::SeqCst);
        assert!(queue.pop(&cancel).is_none());
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn shutdown_aborts_pop_even_with_pending_items() {
        let queue = JobQueue::new();
        let cancel = AtomicBool::new(false);
        queue.push(item(1));
        queue.shutdown();
        assert!(queue.pop(&cancel).is_none());
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn try_pop_and_total_bytes() {
        let queue = JobQueue::new();
        queue.push(item(2));
        queue.push(item(3));
        assert_eq!(queue.total_bytes(), 500);
        assert_eq!(queue.try_pop().map(|value| value.id), Some(2));
        assert_eq!(queue.try_pop().map(|value| value.id), Some(3));
        assert!(queue.try_pop().is_none());
    }
}
