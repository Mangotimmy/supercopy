//! Integration tests for the cross-process run limiter (`maxProcs` / `noWaitProcs`).
//!
//! The limiter uses named kernel mutexes, so two `RunSlots` sets with the same name root behave
//! exactly like two SuperCopy processes of the same user: they contend for the same slots. Each
//! test uses its own name root, so tests cannot interfere with each other or with an installed
//! SuperCopy.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use supercopy::platform::instance::{limit_for_run, RunLimit, RunSlots, SlotOutcome};

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn unique_root(label: &str) -> String {
    format!(
        "SuperCopy.RunSlot.test.{}.{}.{}",
        std::process::id(),
        label,
        UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn acquire(slots: &std::sync::Arc<RunSlots>) -> supercopy::platform::instance::RunSlot {
    match slots.try_acquire() {
        SlotOutcome::Acquired(slot) => slot,
        SlotOutcome::Busy => panic!("expected a free slot"),
        _ => panic!("unexpected slot outcome"),
    }
}

#[test]
fn limit_policy_matches_the_documented_semantics() {
    // maxProcs 0 = unlimited (settings.json can carry it; the dialog offers 1..32).
    assert_eq!(limit_for_run(0, false, false), RunLimit::Unlimited);
    assert_eq!(limit_for_run(0, true, false), RunLimit::Unlimited);

    // Normal runs: one slot per allowed concurrent run, waiting unless noWaitProcs is on.
    assert_eq!(
        limit_for_run(5, false, false),
        RunLimit::Limited {
            slots: 5,
            no_wait: false
        }
    );
    assert_eq!(
        limit_for_run(5, true, false),
        RunLimit::Limited {
            slots: 5,
            no_wait: true
        }
    );

    // --selftest is a diagnostic run: it counts when a slot is free but never waits.
    assert_eq!(
        limit_for_run(5, false, true),
        RunLimit::Limited {
            slots: 5,
            no_wait: true
        }
    );
    // Scheduled /job runs have no special case: this function is the only policy input.
    assert_eq!(
        limit_for_run(5, false, false),
        RunLimit::Limited {
            slots: 5,
            no_wait: false
        }
    );

    // Settings clamps maxProcs to 64 (WaitForMultipleObjects' handle limit).
    assert_eq!(
        limit_for_run(1_000, false, false),
        RunLimit::Limited {
            slots: 64,
            no_wait: false
        }
    );
}

#[test]
fn the_cap_is_enforced_across_independent_instances() {
    let root = unique_root("cap");
    let first = RunSlots::open_with_root(&root, 2).expect("open the first instance's slots");
    let second = RunSlots::open_with_root(&root, 2).expect("open the second instance's slots");

    let first_slot = acquire(&first);
    let second_slot = acquire(&first);
    assert_ne!(first_slot.index(), second_slot.index());

    // A third run (another process) sees every slot busy.
    assert!(
        matches!(second.try_acquire(), SlotOutcome::Busy),
        "the cap must refuse a third concurrent run"
    );
    assert_eq!(second.active_runs(None), 2);

    // Releasing one run frees exactly one slot.
    drop(first_slot);
    assert_eq!(second.active_runs(None), 1);
    let third_slot = acquire(&second);
    assert_eq!(third_slot.index(), 0, "the released slot is reused");

    drop(second_slot);
    drop(third_slot);
    assert_eq!(second.active_runs(None), 0);
}

#[test]
fn a_run_waits_for_a_slot_and_proceeds_after_the_holder_releases() {
    let root = unique_root("wait");
    let main_slots = RunSlots::open_with_root(&root, 1).expect("open the holder's slots");
    let held = acquire(&main_slots);

    let (sender, receiver) = mpsc::channel();
    let waiter_root = root.clone();
    let waiter = std::thread::spawn(move || {
        // A separate set with the same name root behaves like another process of the same user.
        let slots = RunSlots::open_with_root(&waiter_root, 1).expect("open the waiter's slots");
        let cancel = AtomicBool::new(false);
        let outcome = slots.wait_acquire(&cancel, &mut || {});
        let acquired = matches!(outcome, SlotOutcome::Acquired(_));
        sender.send(acquired).expect("report the wait outcome");
        drop(outcome); // the acquiring thread releases the slot
    });

    // While the only slot is held the waiter must keep waiting (no busy-spin result).
    assert!(
        receiver.recv_timeout(Duration::from_millis(300)).is_err(),
        "the waiter must block while the only slot is held"
    );

    let released_at = Instant::now();
    drop(held);
    assert!(
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the waiter must proceed once a slot is free"),
        "the waiter must acquire the released slot"
    );
    assert!(released_at.elapsed() < Duration::from_secs(5));
    waiter.join().expect("waiter thread");
}

#[test]
fn a_crashed_instances_slot_is_recovered_instead_of_locking_others_out() {
    let root = unique_root("stale");
    // This set keeps the named mutex objects alive after the "crashed" instance is gone.
    let observer = RunSlots::open_with_root(&root, 1).expect("open the observer's slots");

    let crashed_root = root.clone();
    let crashed = std::thread::spawn(move || {
        let slots = RunSlots::open_with_root(&crashed_root, 1).expect("open the crashed slots");
        let slot = match slots.try_acquire() {
            SlotOutcome::Acquired(slot) => slot,
            _ => panic!("the crashed instance must get the free slot"),
        };
        // Simulate the process dying while owning the mutex: the slot is never released, and the
        // thread exits, which makes Windows mark the mutex abandoned.
        std::mem::forget(slot);
    });
    crashed.join().expect("crashed thread");

    // The abandoned mutex is granted to the next waiter: nobody stays locked out.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut recovered = None;
    while Instant::now() < deadline {
        if let SlotOutcome::Acquired(slot) = observer.try_acquire() {
            recovered = Some(slot);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let recovered = recovered.expect("an abandoned slot must be recovered");
    assert_eq!(recovered.index(), 0);
    assert_eq!(observer.active_runs(Some(recovered.index())), 1);
    drop(recovered);

    // The recovered slot is a normal slot again.
    let again = acquire(&observer);
    drop(again);
    assert_eq!(observer.active_runs(None), 0);
}

#[test]
fn selftest_runs_count_when_possible_but_never_wait_behind_an_active_instance() {
    // `--selftest` is a diagnostic run: it must not hang CI behind a desktop instance, but it still
    // participates in the accounting when a slot is free.
    let root = unique_root("selftest");
    let desktop = RunSlots::open_with_root(&root, 1).expect("open the desktop instance's slots");
    let held = acquire(&desktop);

    let policy = limit_for_run(1, false, true);
    assert_eq!(
        policy,
        RunLimit::Limited {
            slots: 1,
            no_wait: true
        },
        "--selftest must never block on the cross-process limit"
    );

    // What the app does for that policy: one non-blocking try, then start anyway.
    let selftest = RunSlots::open_with_root(&root, 1).expect("open the selftest slots");
    let started = Instant::now();
    assert!(matches!(selftest.try_acquire(), SlotOutcome::Busy));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the selftest path must never wait"
    );

    // Once the desktop instance finishes, the selftest run is counted normally.
    drop(held);
    let counted = acquire(&selftest);
    drop(counted);
}

#[test]
fn no_wait_reports_busy_immediately_instead_of_blocking() {
    let root = unique_root("no-wait");
    let holder = RunSlots::open_with_root(&root, 1).expect("open the holder's slots");
    let held = acquire(&holder);

    // What the app does for noWaitProcs: a single non-blocking attempt, then start anyway.
    assert_eq!(
        limit_for_run(1, true, false),
        RunLimit::Limited {
            slots: 1,
            no_wait: true
        }
    );
    let no_wait_instance = RunSlots::open_with_root(&root, 1).expect("open the no-wait slots");
    let attempted_at = Instant::now();
    let outcome = no_wait_instance.try_acquire();
    assert!(
        matches!(outcome, SlotOutcome::Busy),
        "no-wait must not take a slot that is already held"
    );
    assert!(
        attempted_at.elapsed() < Duration::from_secs(1),
        "no-wait must return immediately, never block"
    );

    // When a slot is free the no-wait run still takes it, so it is counted normally.
    drop(held);
    let counted = acquire(&no_wait_instance);
    drop(counted);
}

#[test]
fn unlimited_policy_creates_no_slots() {
    assert_eq!(limit_for_run(0, false, false), RunLimit::Unlimited);
    let slots = RunSlots::open_with_root(&unique_root("unlimited"), 0).expect("open");
    assert_eq!(slots.limit(), 0);
    assert!(
        matches!(slots.try_acquire(), SlotOutcome::Busy),
        "with no slots the caller must not believe it holds one"
    );
    assert!(matches!(
        slots.wait_acquire(&AtomicBool::new(false), &mut || {}),
        SlotOutcome::Unavailable
    ));
}
