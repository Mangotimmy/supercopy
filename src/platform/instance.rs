//! Cross-process run coordination for the Integration/Parallel settings
//! "Max number of running SuperCopy procs" (`maxProcs`) and
//! "Don't wait for other running SuperCopy to finish" (`noWaitProcs`).
//!
//! # Semantics (also documented for the tooltip/manual)
//!
//! - The limit is **per user**, across every SuperCopy process of that user: a set of named
//!   run-slot mutexes (`Global\SuperCopy.RunSlot.v1.<user-hash>.<index>`) is shared by all
//!   instances. A process counts as one active run while it holds one slot.
//! - `maxProcs` is the number of slots. `0` (possible through `settings.json`) means **unlimited**:
//!   no slot is taken. The Settings dialog offers 1..32, so unlimited is an advanced/manual value.
//! - A run first tries to take a free slot without blocking. If every slot is busy it **waits**,
//!   pumping window messages (the UI stays responsive and Cancel/Close still work) until a slot
//!   frees up, then proceeds. The slot is held for the whole run: directory scan, transfer and the
//!   post-run bookkeeping on the UI thread.
//! - `noWaitProcs` makes the run **proceed immediately**: it still takes a free slot when one
//!   exists (so it is counted), but when all slots are busy it starts without a slot. The cap can
//!   therefore be exceeded by that instance; that is the documented meaning of "don't wait".
//! - Slots are kernel mutexes, so a **crashed instance cannot lock the others out**: when the
//!   owning thread dies the mutex becomes abandoned, and the next waiter gets it with
//!   `WAIT_ABANDONED` and simply takes over the slot.
//! - `--selftest` runs take a slot when one is free but never wait (a diagnostic run must not hang
//!   behind a desktop instance). Scheduled `/job` runs have no special case: they take, wait,
//!   no-wait and release exactly like an interactive run.
//! - If the coordination mutexes cannot be created at all, the run proceeds without limiting and
//!   logs the reason instead of refusing to copy.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED_0, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateMutexW, ReleaseMutex, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::WindowsProgramming::GetUserNameW;

/// Largest number of slots the coordinator supports. `WaitForMultipleObjects` accepts at most 64
/// handles, which matches the Settings clamp (`max_procs.min(64)`).
pub const MAX_RUN_SLOTS: u32 = 64;

/// Root name of the per-user run-slot mutexes.
pub const SLOT_NAME_ROOT: &str = "SuperCopy.RunSlot.v1";

/// How long a wait slice runs before the UI message pump gets a turn (and cancellation is checked).
const WAIT_SLICE_MS: u32 = 100;

/// The limiter decision for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLimit {
    /// No cross-process limit (`maxProcs` 0).
    Unlimited,
    /// Hold one of `slots` per-user run mutexes. `no_wait` means proceed immediately when busy.
    Limited { slots: u32, no_wait: bool },
}

/// Applies the Settings fields to one run (see the module docs for the exact semantics).
pub fn limit_for_run(max_procs: u32, no_wait_procs: bool, self_test: bool) -> RunLimit {
    let slots = max_procs.min(MAX_RUN_SLOTS);
    if slots == 0 {
        return RunLimit::Unlimited;
    }
    // A self-test is a diagnostic run: it participates in the accounting when a slot is free but
    // must never wait behind a desktop instance (which would hang CI).
    RunLimit::Limited {
        slots,
        no_wait: no_wait_procs || self_test,
    }
}

/// Result of asking the coordinator for a slot.
pub enum SlotOutcome {
    /// The caller owns a slot until the returned [`RunSlot`] is dropped on the same thread.
    Acquired(RunSlot),
    /// Every slot is busy (used by the `noWaitProcs` path and by `try_acquire`).
    Busy,
    /// The wait was cancelled before a slot became free.
    Cancelled,
    /// The coordination objects could not be used; the caller may proceed without a slot.
    Unavailable,
}

/// One guard for an acquired run slot. It must be released (dropped) on the thread that acquired
/// it; if it is dropped elsewhere the mutex stays owned until that thread exits (then it is
/// recovered as abandoned, exactly like a crashed instance).
#[must_use = "dropping the RunSlot releases the cross-process run slot"]
pub struct RunSlot {
    slots: Arc<RunSlots>,
    index: usize,
}

impl RunSlot {
    /// Index of the acquired slot (0-based).
    pub fn index(&self) -> usize {
        self.index
    }
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        if let Some(handle) = self.slots.handles.get(self.index) {
            // SAFETY: the handle is alive (the Arc keeps the slot set alive) and this thread owns
            // the mutex because it acquired the slot.
            let _ = unsafe { ReleaseMutex(*handle) };
        }
        unmark_held_slot(&self.slots.root, self.index);
    }
}

// Named mutexes are recursive: the thread that already owns one can "acquire" it again. A single
// thread must never count the same slot twice (and two simulated instances in one test run on the
// same thread), so every acquisition is tracked per thread and skipped while held.
thread_local! {
    static HELD_SLOTS: RefCell<HashSet<(String, usize)>> = RefCell::new(HashSet::new());
}

fn slot_held_by_this_thread(root: &str, index: usize) -> bool {
    HELD_SLOTS.with(|held| held.borrow().contains(&(root.to_owned(), index)))
}

fn mark_held_slot(root: &str, index: usize) {
    HELD_SLOTS.with(|held| {
        held.borrow_mut().insert((root.to_owned(), index));
    });
}

fn unmark_held_slot(root: &str, index: usize) {
    HELD_SLOTS.with(|held| {
        held.borrow_mut().remove(&(root.to_owned(), index));
    });
}

/// The set of named per-user run-slot mutexes. Shared by every instance of the current user.
pub struct RunSlots {
    handles: Vec<HANDLE>,
    limit: u32,
    root: String,
}

impl RunSlots {
    /// Creates/opens `limit` per-user run-slot mutexes.
    ///
    /// Tries the `Global\` namespace first (so the limit also holds across logon sessions of the
    /// same user), then falls back to `Local\` when the environment cannot create global objects.
    pub fn open(limit: u32) -> Result<Arc<Self>, String> {
        Self::open_with_root(SLOT_NAME_ROOT, limit)
    }

    /// [`Self::open`] with an explicit object-name root.
    ///
    /// Production always uses [`SLOT_NAME_ROOT`]; tests use a unique root so one test's simulated
    /// instances cannot collide with another test (or with an installed SuperCopy).
    pub fn open_with_root(root: &str, limit: u32) -> Result<Arc<Self>, String> {
        let limit = limit.min(MAX_RUN_SLOTS);
        if limit == 0 {
            return Ok(Arc::new(Self {
                handles: Vec::new(),
                limit: 0,
                root: root.to_owned(),
            }));
        }
        let user_tag = current_user_tag();
        match Self::open_namespace(root, &user_tag, limit, "Global") {
            Ok(slots) => Ok(Arc::new(slots)),
            Err(global_error) => match Self::open_namespace(root, &user_tag, limit, "Local") {
                Ok(slots) => Ok(Arc::new(slots)),
                Err(local_error) => Err(format!(
                    "instance: cannot create the run-coordination mutexes: {global_error}; {local_error}"
                )),
            },
        }
    }

    fn open_namespace(
        root: &str,
        user_tag: &str,
        limit: u32,
        namespace: &str,
    ) -> Result<Self, String> {
        let mut handles = Vec::with_capacity(limit as usize);
        for index in 0..limit {
            let name = format!("{namespace}\\{root}.{user_tag}.{index}");
            let wide = to_wide_null(&name);
            // SAFETY: the name is NUL-terminated and lives for the call; no security descriptor
            // and no initial ownership are requested.
            match unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) } {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    for handle in handles {
                        // SAFETY: every handle was created by this function.
                        let _ = unsafe { CloseHandle(handle) };
                    }
                    return Err(format!("CreateMutexW('{name}'): {error}"));
                }
            }
        }
        Ok(Self {
            handles,
            limit,
            root: root.to_owned(),
        })
    }

    /// Number of slots (the `maxProcs` value, clamped to [`MAX_RUN_SLOTS`]).
    pub fn limit(&self) -> u32 {
        self.limit
    }

    /// Takes a free slot without waiting.
    pub fn try_acquire(self: &Arc<Self>) -> SlotOutcome {
        for index in 0..self.handles.len() {
            if slot_held_by_this_thread(&self.root, index) {
                // A named mutex would be acquired recursively by its owning thread; never count
                // the same slot twice.
                continue;
            }
            // SAFETY: the handle is alive for the lifetime of `self`.
            let result = unsafe { WaitForSingleObject(self.handles[index], 0) };
            if result == WAIT_OBJECT_0 || result == WAIT_ABANDONED_0 {
                // WAIT_ABANDONED: the previous owner crashed; ownership is granted to us, so the
                // slot is recovered and no instance stays locked out.
                mark_held_slot(&self.root, index);
                return SlotOutcome::Acquired(RunSlot {
                    slots: Arc::clone(self),
                    index,
                });
            }
        }
        SlotOutcome::Busy
    }

    /// Waits for a free slot, pumping messages every [`WAIT_SLICE_MS`] and honouring `cancel`.
    pub fn wait_acquire(
        self: &Arc<Self>,
        cancel: &AtomicBool,
        pump: &mut dyn FnMut(),
    ) -> SlotOutcome {
        if self.handles.is_empty() {
            return SlotOutcome::Unavailable;
        }
        loop {
            if cancel.load(Ordering::Acquire) {
                return SlotOutcome::Cancelled;
            }
            match self.try_acquire() {
                SlotOutcome::Busy => {}
                outcome => return outcome,
            }
            // Skip slots this thread already holds (a recursive wait would double-count).
            let available: Vec<(usize, HANDLE)> = (0..self.handles.len())
                .filter(|index| !slot_held_by_this_thread(&self.root, *index))
                .map(|index| (index, self.handles[index]))
                .collect();
            if available.is_empty() {
                return SlotOutcome::Busy;
            }
            let handles: Vec<HANDLE> = available.iter().map(|(_, handle)| *handle).collect();
            // SAFETY: every handle is alive; bWaitAll = false; the wait owns the mutex on success.
            let wait = unsafe { WaitForMultipleObjects(&handles, false, WAIT_SLICE_MS) };
            let code = wait.0;
            let object_base = WAIT_OBJECT_0.0;
            let abandoned_base = WAIT_ABANDONED_0.0;
            let count = handles.len() as u32;
            if code >= object_base && code < object_base + count {
                let index = available[(code - object_base) as usize].0;
                mark_held_slot(&self.root, index);
                return SlotOutcome::Acquired(RunSlot {
                    slots: Arc::clone(self),
                    index,
                });
            }
            if code >= abandoned_base && code < abandoned_base + count {
                // A crashed instance's mutex: ownership is granted to us, so the slot is recovered.
                let index = available[(code - abandoned_base) as usize].0;
                mark_held_slot(&self.root, index);
                return SlotOutcome::Acquired(RunSlot {
                    slots: Arc::clone(self),
                    index,
                });
            }
            if code == WAIT_FAILED.0 {
                return SlotOutcome::Unavailable;
            }
            // WAIT_TIMEOUT (or an unexpected code): let the UI breathe and check cancellation.
            pump();
        }
    }

    /// Snapshot of the active runs for the status line. `skip` = a slot the caller already holds
    /// (probing it would be a recursive mutex acquisition).
    pub fn active_runs(&self, skip: Option<usize>) -> usize {
        let mut active = 0usize;
        for index in 0..self.handles.len() {
            if skip == Some(index) || slot_held_by_this_thread(&self.root, index) {
                active += 1;
                continue;
            }
            // SAFETY: the handle is alive. A zero-timeout wait takes the mutex when it is free;
            // release it immediately so the probe leaves no ownership behind.
            match unsafe { WaitForSingleObject(self.handles[index], 0) } {
                WAIT_TIMEOUT => active += 1,
                WAIT_OBJECT_0 | WAIT_ABANDONED_0 => {
                    let _ = unsafe { ReleaseMutex(self.handles[index]) };
                }
                _ => {}
            }
        }
        active
    }
}

impl Drop for RunSlots {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            // SAFETY: every handle was created/opened by `RunSlots`.
            let _ = unsafe { CloseHandle(handle) };
        }
    }
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Stable, name-safe tag for the current user (`DOMAIN\user` contains a backslash, which is not
/// allowed in kernel object names).
fn current_user_tag() -> String {
    let user = current_user_name();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in user.to_ascii_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn current_user_name() -> String {
    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    // SAFETY: the buffer and its length are live and correctly sized.
    let result = unsafe { GetUserNameW(PWSTR(buffer.as_mut_ptr()), &mut size) };
    if result.is_ok() && size > 1 {
        return String::from_utf16_lossy(&buffer[..(size as usize - 1)]);
    }
    std::env::var("USERNAME").unwrap_or_else(|_| "default".to_owned())
}
