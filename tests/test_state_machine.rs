//! Integration test: State machine transitions, validity table, and reachability
//! Port of `tests/test_state_machine.cpp`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use supercopy::core::state_machine::{EngineState, StateMachineHarness};

#[test]
fn state_machine_valid_lifecycle_transitions() {
    let sm = StateMachineHarness::new();
    assert_eq!(sm.current_state(), EngineState::Idle);

    let transitions = Arc::new(Mutex::new(Vec::new()));
    let t_clone = Arc::clone(&transitions);
    sm.set_state_change_callback(Some(Arc::new(move |old_s, new_s| {
        t_clone.lock().unwrap().push((old_s, new_s));
    })));

    // Normal complete lifecycle
    assert!(sm.transition_to(EngineState::Scanning));
    assert!(sm.transition_to(EngineState::Queued));
    assert!(sm.transition_to(EngineState::Copying));
    assert!(sm.transition_to(EngineState::Paused));
    assert!(sm.transition_to(EngineState::Copying));
    assert!(sm.transition_to(EngineState::Completed));
    assert!(sm.transition_to(EngineState::Idle));

    let recorded = transitions.lock().unwrap().clone();
    assert_eq!(recorded.len(), 7);
    assert_eq!(recorded[0], (EngineState::Idle, EngineState::Scanning));
    assert_eq!(recorded[2], (EngineState::Queued, EngineState::Copying));
    assert_eq!(recorded[3], (EngineState::Copying, EngineState::Paused));
    assert_eq!(recorded[5], (EngineState::Copying, EngineState::Completed));
}

#[test]
fn state_machine_conflict_and_cancel_flows() {
    // Conflict wait flow
    let sm = StateMachineHarness::new();
    assert!(sm.transition_to(EngineState::Queued));
    assert!(sm.transition_to(EngineState::Copying));
    assert!(sm.transition_to(EngineState::ConflictWait));
    assert!(sm.transition_to(EngineState::Copying));
    assert!(sm.transition_to(EngineState::Completed));

    // Cancel flow
    let sm2 = StateMachineHarness::new();
    assert!(sm2.transition_to(EngineState::Queued));
    assert!(sm2.transition_to(EngineState::Copying));
    assert!(sm2.transition_to(EngineState::Cancelled));
    assert_eq!(sm2.current_state(), EngineState::Cancelled);
    assert!(sm2.transition_to(EngineState::Idle));
}

#[test]
fn state_machine_invalid_transitions_rejection() {
    let sm = StateMachineHarness::new();

    // Cannot pause when idle
    assert!(!sm.transition_to(EngineState::Paused));
    assert_eq!(sm.current_state(), EngineState::Idle);

    // Cannot transition directly from scanning to completed
    assert!(sm.transition_to(EngineState::Scanning));
    assert!(!sm.transition_to(EngineState::Completed));
    assert_eq!(sm.current_state(), EngineState::Scanning);

    // Reset to Idle via Cancelled -> Idle
    assert!(sm.transition_to(EngineState::Cancelled));
    assert!(sm.transition_to(EngineState::Idle));

    // Cannot copy from completed without reset
    assert!(sm.transition_to(EngineState::Queued));
    assert!(sm.transition_to(EngineState::Copying));
    assert!(sm.transition_to(EngineState::Completed));
    assert!(!sm.transition_to(EngineState::Copying));
}

#[test]
fn state_machine_string_representation() {
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Idle),
        "Idle"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Copying),
        "Copying"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Paused),
        "Paused"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::ConflictWait),
        "ConflictWait"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Completed),
        "Completed"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Cancelled),
        "Cancelled"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Failed),
        "Failed"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Scanning),
        "Scanning"
    );
    assert_eq!(
        StateMachineHarness::state_to_string(EngineState::Queued),
        "Queued"
    );
}

#[test]
fn state_machine_full_transition_table_completeness() {
    let states = [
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

    let valid_transitions = [
        (EngineState::Idle, EngineState::Scanning),
        (EngineState::Idle, EngineState::Queued),
        (EngineState::Scanning, EngineState::Queued),
        (EngineState::Scanning, EngineState::Cancelled),
        (EngineState::Scanning, EngineState::Failed),
        (EngineState::Queued, EngineState::Copying),
        (EngineState::Queued, EngineState::Cancelled),
        (EngineState::Copying, EngineState::Paused),
        (EngineState::Copying, EngineState::ConflictWait),
        (EngineState::Copying, EngineState::Completed),
        (EngineState::Copying, EngineState::Cancelled),
        (EngineState::Copying, EngineState::Failed),
        (EngineState::Paused, EngineState::Copying),
        (EngineState::Paused, EngineState::Cancelled),
        (EngineState::ConflictWait, EngineState::Copying),
        (EngineState::ConflictWait, EngineState::Cancelled),
        (EngineState::ConflictWait, EngineState::Failed),
        (EngineState::Completed, EngineState::Idle),
        (EngineState::Cancelled, EngineState::Idle),
        (EngineState::Failed, EngineState::Idle),
    ];

    let contains = |from: EngineState, to: EngineState| -> bool {
        valid_transitions.iter().any(|&(f, t)| f == from && t == to)
    };

    // 1. Exhaustive 9x9 table check
    for &from in &states {
        for &to in &states {
            let expected = (from == to) || contains(from, to);
            assert_eq!(
                StateMachineHarness::can_transition(from, to),
                expected,
                "transition from {:?} to {:?}",
                from,
                to
            );
        }
    }

    // 2. Reachability from Idle (BFS)
    let mut reachable = HashSet::new();
    reachable.insert(EngineState::Idle);
    let mut grew = true;
    while grew {
        grew = false;
        let current_set: Vec<EngineState> = reachable.iter().copied().collect();
        for &from in &current_set {
            for &to in &states {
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
    for &s in &states {
        assert!(
            reachable.contains(&s),
            "state {:?} must be reachable from Idle",
            s
        );
    }

    // 3. Every state has at least one outgoing transition
    for &from in &states {
        let has_outgoing = states
            .iter()
            .any(|&to| from != to && StateMachineHarness::can_transition(from, to));
        assert!(
            has_outgoing,
            "state {:?} must have at least one outgoing transition",
            from
        );
    }

    // 4. Non-placeholder string representations
    for &s in &states {
        assert_ne!(StateMachineHarness::state_to_string(s), "Unknown");
    }
}
