//! SSH host-key trust prompts: the bridge between the worker-thread SSH transport and the UI.
//!
//! The transport never touches a window (AGENTS.md invariant 2). Two prompters implement the
//! core [`HostKeyPrompter`] trait:
//!
//! * [`InlineHostKeyPrompter`] — for the site manager, which connects on the UI thread and can
//!   show the verification dialog directly.
//! * [`WindowHostKeyPrompter`] — installed process-wide for the transfer engine. It posts
//!   [`MSG_HOST_KEY_PROMPT`] to the main window and waits, in short slices, for the answer; a
//!   shutdown or a bounded timeout resolves to [`HostKeyDecision::Abort`] (never trust).
//!
//! A shutdown in progress cannot leave a worker blocked: the wait wakes every 100 ms and aborts
//! as soon as [`clear_main_window`] runs, so closing the window does not wait out the timeout.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::core::remote::ssh::{HostKeyDecision, HostKeyPrompt, HostKeyPrompter};
use crate::ui::dialogs;

/// App-private message: `lparam` is a `Box<Arc<SharedPrompt>>` owned by the UI handler.
pub const MSG_HOST_KEY_PROMPT: u32 = WM_APP + 26;

/// Default bounded wait for an engine prompt. The UI normally answers in a second or two; the
/// bound exists so a vanished window cannot wedge a transfer thread forever.
const DEFAULT_PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

static MAIN_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Records the window prompts are shown on. Called by `MainWindow::create`.
pub fn set_main_window(window: HWND) {
    MAIN_WINDOW.store(window.0 as isize, Ordering::Release);
}

/// Forgets the window and aborts every waiter. Called by `MainWindow::on_destroy`, before the
/// engine shutdown waits for its workers.
pub fn clear_main_window() {
    MAIN_WINDOW.store(0, Ordering::Release);
}

fn main_window() -> Option<HWND> {
    let raw = MAIN_WINDOW.load(Ordering::Acquire);
    (raw != 0).then(|| HWND(raw as *mut core::ffi::c_void))
}

/// UI-thread prompter for the site manager's Connect & Browse path.
pub struct InlineHostKeyPrompter {
    owner: isize,
}

impl InlineHostKeyPrompter {
    pub fn new(owner: HWND) -> Self {
        Self {
            owner: owner.0 as isize,
        }
    }
}

impl HostKeyPrompter for InlineHostKeyPrompter {
    fn decide(&mut self, prompt: &HostKeyPrompt) -> HostKeyDecision {
        dialogs::show_host_key_prompt(HWND(self.owner as *mut core::ffi::c_void), prompt)
    }
}

/// The answer slot shared by the posting worker and the UI thread.
pub struct SharedPrompt {
    prompt: HostKeyPrompt,
    decision: Mutex<Option<HostKeyDecision>>,
    answered: Condvar,
}

impl SharedPrompt {
    fn new(prompt: &HostKeyPrompt) -> Self {
        Self {
            prompt: prompt.clone(),
            decision: Mutex::new(None),
            answered: Condvar::new(),
        }
    }

    fn answer(&self, decision: HostKeyDecision) {
        let mut guard = self.decision.lock().unwrap_or_else(|error| error.into_inner());
        *guard = Some(decision);
        self.answered.notify_all();
    }

    /// Waits until the UI answers or the deadline passes; aborting is the timeout result.
    ///
    /// `keep_waiting` is checked every 100 ms so window shutdown aborts a blocked worker without
    /// waiting out the full timeout.
    fn wait(&self, timeout: Duration, keep_waiting: &dyn Fn() -> bool) -> HostKeyDecision {
        let deadline = Instant::now() + timeout;
        let mut guard = self.decision.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if let Some(decision) = *guard {
                return decision;
            }
            let now = Instant::now();
            if now >= deadline || !keep_waiting() {
                return HostKeyDecision::Abort;
            }
            let slice = (deadline - now).min(Duration::from_millis(100));
            let (next, _) = self
                .answered
                .wait_timeout(guard, slice)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
    }
}

/// Process-wide prompter the transfer engine installs via
/// [`crate::core::remote::ssh::set_host_key_prompter_factory`].
pub struct WindowHostKeyPrompter;

impl Default for WindowHostKeyPrompter {
    fn default() -> Self {
        Self
    }
}

impl WindowHostKeyPrompter {
    pub fn new() -> Self {
        Self
    }
}

impl HostKeyPrompter for WindowHostKeyPrompter {
    fn decide(&mut self, prompt: &HostKeyPrompt) -> HostKeyDecision {
        self.decide_with_timeout(prompt, DEFAULT_PROMPT_TIMEOUT)
    }
}

impl WindowHostKeyPrompter {
    fn decide_with_timeout(&mut self, prompt: &HostKeyPrompt, timeout: Duration) -> HostKeyDecision {
        let Some(window) = main_window() else {
            return HostKeyDecision::Abort;
        };
        let shared = Arc::new(SharedPrompt::new(prompt));
        // The UI handler owns this box and drops it after the dialog. If the post fails we keep
        // ownership here and drop it ourselves; a timed-out wait deliberately leaks the box only
        // if the window vanished after a successful post (the process is going away at that point).
        let raw = Box::into_raw(Box::new(shared.clone()));
        let posted = unsafe {
            PostMessageW(
                window,
                MSG_HOST_KEY_PROMPT,
                WPARAM(0),
                LPARAM(raw as isize),
            )
        };
        if posted.is_err() {
            drop(unsafe { Box::from_raw(raw) });
            return HostKeyDecision::Abort;
        }
        shared.wait(timeout, &|| main_window().is_some())
    }
}

/// Handles [`MSG_HOST_KEY_PROMPT`] on the UI thread: shows the modal dialog, records the answer
/// and wakes the worker. `lparam` is the `Box<Arc<SharedPrompt>>` created by the prompter.
///
/// # Safety
/// `lparam` must be a pointer produced by `WindowHostKeyPrompter`'s `PostMessageW` call, and this
/// function must run once per posted pointer (the main window's message loop guarantees both).
pub unsafe fn handle_prompt_message(owner: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let boxed = unsafe { Box::from_raw(lparam.0 as *mut Arc<SharedPrompt>) };
    let decision = dialogs::show_host_key_prompt(owner, &boxed.prompt);
    boxed.answer(decision);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn prompt(is_changed: bool) -> HostKeyPrompt {
        HostKeyPrompt {
            host: "nas.example.com".into(),
            port: 22,
            key_type: "ssh-rsa".into(),
            fingerprint_sha256: "SHA256:abc".into(),
            is_changed,
            previous_fingerprint_sha256: is_changed.then(|| "SHA256:old".to_string()),
            known_hosts_path: PathBuf::from("known_hosts"),
            known_hosts_line: None,
        }
    }

    #[test]
    fn shared_prompt_answers_and_timeout_aborts() {
        let shared = SharedPrompt::new(&prompt(false));
        let waiter = Arc::new(shared);
        let other = waiter.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            other.answer(HostKeyDecision::TrustOnce);
        });
        assert_eq!(
            waiter.wait(Duration::from_secs(5), &|| true),
            HostKeyDecision::TrustOnce
        );

        let unanswered = Arc::new(SharedPrompt::new(&prompt(false)));
        let started = Instant::now();
        assert_eq!(
            unanswered.wait(Duration::from_millis(120), &|| true),
            HostKeyDecision::Abort
        );
        assert!(started.elapsed() >= Duration::from_millis(120));

        // A window that goes away wakes the waiter immediately, without the timeout.
        let started = Instant::now();
        assert_eq!(
            unanswered.wait(Duration::from_secs(30), &|| false),
            HostKeyDecision::Abort
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn no_window_aborts_instead_of_trusting() {
        clear_main_window();
        let decision = WindowHostKeyPrompter::new().decide(&prompt(false));
        assert_eq!(decision, HostKeyDecision::Abort);
    }
}
