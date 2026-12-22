//! Thread-safe file conflict prompt bridge (`ConflictPolicy::Ask`) between worker threads and UI.
//!
//! Enforces `AGENTS.md` invariant 2: worker threads never touch Win32 windows directly.
//! Instead, each worker acquires a batch serializer lock, checks whether the user already selected
//! "Apply to all remaining conflicts" for the active transfer run, and otherwise posts
//! [`MSG_CONFLICT_PROMPT`] to the main window and waits in short slices on a `Condvar`.
//! Window shutdown or timeout safely aborts without deadlocking workers.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::core::types::{ConflictCallback, ConflictResolution, JobItem};
use crate::ui::dialogs;

/// App-private message posted from a copy worker to request an interactive conflict resolution.
pub const MSG_CONFLICT_PROMPT: u32 = WM_APP + 40;

/// Maximum time a worker waits for a human conflict decision before safely skipping.
const DEFAULT_CONFLICT_TIMEOUT: Duration = Duration::from_secs(300);

static MAIN_WINDOW: AtomicIsize = AtomicIsize::new(0);
static PROMPT_SERIALIZER: Mutex<()> = Mutex::new(());
static BATCH_DECISION: Mutex<Option<ConflictResolution>> = Mutex::new(None);

/// Registers the main window that handles [`MSG_CONFLICT_PROMPT`].
pub fn set_main_window(window: HWND) {
    MAIN_WINDOW.store(window.0 as isize, Ordering::Release);
}

/// Clears the registered main window so any blocked worker wakes up promptly on shutdown.
pub fn clear_main_window() {
    MAIN_WINDOW.store(0, Ordering::Release);
    reset_batch_decision();
}

/// Clears any remembered "Apply to all" resolution before starting a new transfer run.
pub fn reset_batch_decision() {
    let mut guard = BATCH_DECISION
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

/// Records an "Apply to all" resolution for the current transfer run.
pub fn set_batch_decision(decision: ConflictResolution) {
    let mut guard = BATCH_DECISION
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(decision);
}

/// Returns the cached "Apply to all" resolution, if set for this run.
pub fn batch_decision() -> Option<ConflictResolution> {
    *BATCH_DECISION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn main_window() -> Option<HWND> {
    let raw = MAIN_WINDOW.load(Ordering::Acquire);
    (raw != 0).then(|| HWND(raw as *mut core::ffi::c_void))
}

/// Shared answer slot between a copy worker thread and the UI thread.
pub struct SharedConflictPrompt {
    item: JobItem,
    existing_destination: String,
    answer: Mutex<Option<(ConflictResolution, bool)>>,
    ready: Condvar,
}

impl SharedConflictPrompt {
    fn new(item: &JobItem, existing_destination: &str) -> Self {
        Self {
            item: item.clone(),
            existing_destination: existing_destination.to_owned(),
            answer: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn complete(&self, resolution: ConflictResolution, apply_to_all: bool) {
        let mut guard = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((resolution, apply_to_all));
        self.ready.notify_all();
    }

    fn wait(
        &self,
        timeout: Duration,
        keep_waiting: &dyn Fn() -> bool,
    ) -> (ConflictResolution, bool) {
        let deadline = Instant::now() + timeout;
        let mut guard = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = *guard {
                return res;
            }
            let now = Instant::now();
            if now >= deadline || !keep_waiting() {
                return (ConflictResolution::Skip, false);
            }
            let slice = (deadline - now).min(Duration::from_millis(100));
            let (next, _) = self
                .ready
                .wait_timeout(guard, slice)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

/// Builds a [`ConflictCallback`] suitable for `CopyEngine::set_conflict_callback`.
pub fn make_window_conflict_callback() -> ConflictCallback {
    Arc::new(|item: &JobItem, existing_destination: &str| {
        resolve_via_window(item, existing_destination, DEFAULT_CONFLICT_TIMEOUT)
    })
}

fn resolve_via_window(
    item: &JobItem,
    existing_destination: &str,
    timeout: Duration,
) -> ConflictResolution {
    // Serialize prompts across worker threads so multiple conflicting files open one dialog at a
    // time and "Apply to all" immediately answers all queued workers without extra popups.
    let _serial = PROMPT_SERIALIZER
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    if let Some(cached) = batch_decision() {
        return cached;
    }

    let Some(window) = main_window() else {
        return ConflictResolution::Skip;
    };

    let shared = Arc::new(SharedConflictPrompt::new(item, existing_destination));
    let raw = Box::into_raw(Box::new(Arc::clone(&shared)));
    let posted = unsafe {
        PostMessageW(
            window,
            MSG_CONFLICT_PROMPT,
            WPARAM(0),
            LPARAM(raw as isize),
        )
    };
    if posted.is_err() {
        unsafe {
            drop(Box::from_raw(raw));
        }
        return ConflictResolution::Skip;
    }

    let (resolution, apply_to_all) = shared.wait(timeout, &|| main_window().is_some());
    if apply_to_all || resolution == ConflictResolution::Cancel {
        set_batch_decision(resolution);
    }
    resolution
}

/// Handles [`MSG_CONFLICT_PROMPT`] on the UI thread: displays the Fluent conflict modal and wakes
/// the waiting worker thread.
///
/// # Safety
/// `lparam` must be a heap pointer created by [`resolve_via_window`] and consumed exactly once.
pub unsafe fn handle_prompt_message(owner: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let boxed = unsafe { Box::from_raw(lparam.0 as *mut Arc<SharedConflictPrompt>) };
    let (resolution, apply_to_all) =
        dialogs::ask_conflict_with_apply_all(owner, &boxed.item, &boxed.existing_destination);
    boxed.complete(resolution, apply_to_all);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_window_safely_skips_instead_of_blocking() {
        clear_main_window();
        let item = JobItem {
            source: r"C:\src\a.txt".into(),
            destination: r"D:\dst\a.txt".into(),
            size: 123,
            ..JobItem::default()
        };
        let res = resolve_via_window(&item, r"D:\dst\a.txt", Duration::from_millis(50));
        assert_eq!(res, ConflictResolution::Skip);
    }

    #[test]
    fn batch_decision_applies_to_all_until_reset() {
        clear_main_window();
        set_batch_decision(ConflictResolution::Rename);
        let item = JobItem::default();
        assert_eq!(
            resolve_via_window(&item, r"D:\dst\file.txt", Duration::from_millis(50)),
            ConflictResolution::Rename
        );
        reset_batch_decision();
        assert_eq!(batch_decision(), None);
        assert_eq!(
            resolve_via_window(&item, r"D:\dst\file.txt", Duration::from_millis(50)),
            ConflictResolution::Skip
        );
    }

    #[test]
    fn shared_prompt_wakes_on_answer_and_aborts_when_window_closes() {
        let item = JobItem::default();
        let prompt = Arc::new(SharedConflictPrompt::new(&item, r"D:\dst\file.txt"));
        let responder = Arc::clone(&prompt);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            responder.complete(ConflictResolution::Overwrite, true);
        });
        assert_eq!(
            prompt.wait(Duration::from_secs(2), &|| true),
            (ConflictResolution::Overwrite, true)
        );

        let prompt2 = Arc::new(SharedConflictPrompt::new(&item, r"D:\dst\file2.txt"));
        let start = Instant::now();
        assert_eq!(
            prompt2.wait(Duration::from_secs(10), &|| false),
            (ConflictResolution::Skip, false)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
