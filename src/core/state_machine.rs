//! Engine lifecycle state machine — port of `src/core/StateMachineHarness.cpp`.

use std::sync::Mutex;

use crate::core::types::ItemState;

/// High-level engine state (port of `EngineState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EngineState {
    /// No run active; the engine is reusable.
    #[default]
    Idle,
    /// Enumerating sources into job items.
    Scanning,
    /// Items queued, workers about to start.
    Queued,
    /// At least one worker is transferring.
    Copying,
    /// All workers are waiting on the pause event.
    Paused,
    /// A worker is waiting for the UI to answer a conflict.
    ConflictWait,
    /// The run finished successfully (terminal).
    Completed,
    /// The run was cancelled (terminal).
    Cancelled,
    /// The run failed (terminal).
    Failed,
}

/// Callback invoked after a successful transition: `(old_state, new_state)`.
pub type StateChangeCallback = std::sync::Arc<dyn Fn(EngineState, EngineState) + Send + Sync>;

/// Thread-safe holder for the current engine state (port of `StateMachineHarness`).
pub struct StateMachineHarness {
    current_state: Mutex<EngineState>,
    callback: Mutex<Option<StateChangeCallback>>,
}

impl StateMachineHarness {
    /// Starts in [`EngineState::Idle`].
    pub fn new() -> Self {
        Self::with_initial(EngineState::Idle)
    }

    /// Starts in `initial_state`.
    pub fn with_initial(initial_state: EngineState) -> Self {
        Self {
            current_state: Mutex::new(initial_state),
            callback: Mutex::new(None),
        }
    }

    /// Current state (poisoning is recovered: the state is a plain `Copy` enum).
    pub fn current_state(&self) -> EngineState {
        *self
            .current_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True when `from -> to` is allowed. Self-transitions are always allowed (no-op).
    ///
    /// Exact port of `StateMachineHarness::CanTransition`.
    pub fn can_transition(from: EngineState, to: EngineState) -> bool {
        if from == to {
            return true;
        }
        match from {
            EngineState::Idle => matches!(to, EngineState::Scanning | EngineState::Queued),
            EngineState::Scanning => matches!(
                to,
                EngineState::Queued | EngineState::Cancelled | EngineState::Failed
            ),
            EngineState::Queued => {
                matches!(to, EngineState::Copying | EngineState::Cancelled)
            }
            EngineState::Copying => matches!(
                to,
                EngineState::Paused
                    | EngineState::ConflictWait
                    | EngineState::Completed
                    | EngineState::Cancelled
                    | EngineState::Failed
            ),
            EngineState::Paused => {
                matches!(to, EngineState::Copying | EngineState::Cancelled)
            }
            EngineState::ConflictWait => matches!(
                to,
                EngineState::Copying | EngineState::Cancelled | EngineState::Failed
            ),
            EngineState::Completed | EngineState::Cancelled | EngineState::Failed => {
                matches!(to, EngineState::Idle)
            }
        }
    }

    /// Attempts a transition; returns true when it was valid and applied. The callback is
    /// invoked outside the lock (deadlock prevention, exactly like the C++ implementation).
    pub fn transition_to(&self, new_state: EngineState) -> bool {
        let old_state;
        let callback;
        {
            let mut current = self
                .current_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !Self::can_transition(*current, new_state) {
                return false;
            }
            if *current == new_state {
                return true;
            }
            old_state = *current;
            *current = new_state;
            callback = self
                .callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
        }
        if let Some(callback) = callback {
            callback(old_state, new_state);
        }
        true
    }

    /// Forces the state back to [`EngineState::Idle`]. Invokes the callback when the previous
    /// state was not already Idle (port of `StateMachineHarness::Reset`).
    pub fn reset(&self) {
        let old_state;
        let callback;
        {
            let mut current = self
                .current_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            old_state = *current;
            *current = EngineState::Idle;
            callback = self
                .callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
        }
        if let Some(callback) = callback {
            if old_state != EngineState::Idle {
                callback(old_state, EngineState::Idle);
            }
        }
    }

    /// Installs (or clears) the transition callback.
    pub fn set_state_change_callback(&self, callback: Option<StateChangeCallback>) {
        *self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = callback;
    }

    /// Stable display name used by logs and the UI.
    pub fn state_to_string(state: EngineState) -> &'static str {
        match state {
            EngineState::Idle => "Idle",
            EngineState::Scanning => "Scanning",
            EngineState::Queued => "Queued",
            EngineState::Copying => "Copying",
            EngineState::Paused => "Paused",
            EngineState::ConflictWait => "ConflictWait",
            EngineState::Completed => "Completed",
            EngineState::Cancelled => "Cancelled",
            EngineState::Failed => "Failed",
        }
    }

    /// Convenience mapping from a terminal item state (used by UI aggregation code).
    pub fn item_state_to_engine_state(state: ItemState) -> EngineState {
        match state {
            ItemState::Pending | ItemState::Queued => EngineState::Queued,
            ItemState::Copying => EngineState::Copying,
            ItemState::Paused => EngineState::Paused,
            ItemState::Done => EngineState::Completed,
            ItemState::Failed => EngineState::Failed,
            ItemState::Skipped | ItemState::Cancelled => EngineState::Cancelled,
        }
    }
}

impl Default for StateMachineHarness {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const STATES: [EngineState; 9] = [
        EngineState::Idle,
        EngineState::Scanning,
        EngineState::Queued,
        EngineState::Copying,
        EngineState::Paused,
        EngineState::ConflictWait,
        EngineState::Completed,
        EngineState::Cancelled,
        EngineState::Failed,
    ];

    fn valid_transition(from: EngineState, to: EngineState) -> bool {
        use EngineState::*;
        matches!(
            (from, to),
            (Idle, Scanning)
                | (Idle, Queued)
                | (Scanning, Queued)
                | (Scanning, Cancelled)
                | (Scanning, Failed)
                | (Queued, Copying)
                | (Queued, Cancelled)
                | (Copying, Paused)
                | (Copying, ConflictWait)
                | (Copying, Completed)
                | (Copying, Cancelled)
                | (Copying, Failed)
                | (Paused, Copying)
                | (Paused, Cancelled)
                | (ConflictWait, Copying)
                | (ConflictWait, Cancelled)
                | (ConflictWait, Failed)
                | (Completed, Idle)
                | (Cancelled, Idle)
                | (Failed, Idle)
        )
    }

    #[test]
    fn full_transition_table_is_exact() {
        for from in STATES {
            for to in STATES {
                let expected = from == to || valid_transition(from, to);
                assert_eq!(
                    StateMachineHarness::can_transition(from, to),
                    expected,
                    "unexpected result for {from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn lifecycle_transitions_fire_callbacks() {
        let transitions = Arc::new(Mutex::new(Vec::new()));
        let transitions_for_callback = transitions.clone();
        let machine = StateMachineHarness::new();
        machine.set_state_change_callback(Some(Arc::new(move |old_state, new_state| {
            transitions_for_callback
                .lock()
                .expect("lock transitions")
                .push((old_state, new_state));
        })));

        assert!(machine.transition_to(EngineState::Scanning));
        assert!(machine.transition_to(EngineState::Queued));
        assert!(machine.transition_to(EngineState::Copying));
        assert!(machine.transition_to(EngineState::Paused));
        assert!(machine.transition_to(EngineState::Copying));
        assert!(machine.transition_to(EngineState::Completed));
        assert!(machine.transition_to(EngineState::Idle));

        let recorded = transitions.lock().expect("lock transitions").clone();
        assert_eq!(recorded.len(), 7);
        assert_eq!(recorded[0], (EngineState::Idle, EngineState::Scanning));
        assert_eq!(recorded[2], (EngineState::Queued, EngineState::Copying));
        assert_eq!(recorded[5], (EngineState::Copying, EngineState::Completed));
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        let machine = StateMachineHarness::new();
        assert!(!machine.transition_to(EngineState::Paused));
        assert_eq!(machine.current_state(), EngineState::Idle);

        assert!(machine.transition_to(EngineState::Scanning));
        assert!(!machine.transition_to(EngineState::Completed));
        assert_eq!(machine.current_state(), EngineState::Scanning);

        machine.reset();
        assert!(machine.transition_to(EngineState::Queued));
        assert!(machine.transition_to(EngineState::Copying));
        assert!(machine.transition_to(EngineState::Completed));
        assert!(!machine.transition_to(EngineState::Copying));
    }

    #[test]
    fn reset_notifies_only_when_leaving_a_non_idle_state() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_callback = calls.clone();
        let machine = StateMachineHarness::with_initial(EngineState::Failed);
        machine.set_state_change_callback(Some(Arc::new(move |_old, _new| {
            calls_for_callback.fetch_add(1, Ordering::SeqCst);
        })));
        machine.reset();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        machine.reset();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn string_representation_is_complete() {
        for state in STATES {
            assert_ne!(StateMachineHarness::state_to_string(state), "Unknown");
        }
        assert_eq!(
            StateMachineHarness::state_to_string(EngineState::ConflictWait),
            "ConflictWait"
        );
    }

    #[test]
    fn every_state_is_reachable_and_has_an_outgoing_edge() {
        use std::collections::HashSet;
        let mut reachable = HashSet::new();
        reachable.insert(EngineState::Idle);
        let mut grew = true;
        while grew {
            grew = false;
            for from in STATES {
                if !reachable.contains(&from) {
                    continue;
                }
                for to in STATES {
                    if from != to
                        && StateMachineHarness::can_transition(from, to)
                        && !reachable.contains(&to)
                    {
                        reachable.insert(to);
                        grew = true;
                    }
                }
            }
        }
        assert_eq!(reachable.len(), STATES.len());
        for state in STATES {
            assert!(STATES
                .iter()
                .any(|to| *to != state && StateMachineHarness::can_transition(state, *to)));
        }
    }
}
