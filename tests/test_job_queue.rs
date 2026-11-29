//! Integration test: JobQueue concurrency, cancellation, sealing and drain semantics
//! Port of `tests/test_job_queue.cpp`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use supercopy::core::queue::JobQueue;
use supercopy::core::types::JobItem;

fn make_queue_item(id: u64) -> JobItem {
    JobItem {
        id,
        size: id * 100,
        source: format!("source_{id}"),
        destination: format!("dest_{id}"),
        ..JobItem::default()
    }
}

#[test]
fn job_queue_push_pop_basics() {
    let queue = JobQueue::new();
    let cancel = AtomicBool::new(false);

    queue.push(make_queue_item(1));
    assert_eq!(queue.len(), 1);

    let out = queue.pop(&cancel).expect("pop should return item");
    assert_eq!(out.id, 1);
    assert!(queue.is_empty());
}

#[test]
fn job_queue_pop_blocks_until_sealed_then_reports_completion() {
    let queue = Arc::new(JobQueue::new());
    let cancel = Arc::new(AtomicBool::new(false));

    let (tx, rx) = channel();
    let q_clone = Arc::clone(&queue);
    let c_clone = Arc::clone(&cancel);

    thread::spawn(move || {
        let res = q_clone.pop(&c_clone);
        tx.send(res).unwrap();
    });

    // Empty and unsealed: Pop must not return yet
    assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
    assert!(!queue.is_sealed());

    queue.seal();
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pop should return after seal");
    assert!(res.is_none()); // returns None on drain/completion
}

#[test]
fn job_queue_sealed_queue_drains_then_refuses() {
    let queue = JobQueue::new();
    let cancel = AtomicBool::new(false);

    let batch = [make_queue_item(1), make_queue_item(2)];
    queue.push_batch(&batch);
    queue.seal();

    let out1 = queue.pop(&cancel).expect("pop 1 should succeed");
    assert_eq!(out1.id, 1);
    let out2 = queue.pop(&cancel).expect("pop 2 should succeed");
    assert_eq!(out2.id, 2);
    assert!(queue.pop(&cancel).is_none());
}

#[test]
fn job_queue_clear_resets_sealed_and_shutdown_for_reuse() {
    let queue = JobQueue::new();
    let cancel = AtomicBool::new(false);

    queue.push(make_queue_item(1));
    queue.seal();
    queue.shutdown();
    assert!(queue.is_shutdown());
    assert!(queue.is_sealed());

    queue.clear();
    assert!(!queue.is_shutdown());
    assert!(!queue.is_sealed());
    assert!(queue.is_empty());

    queue.push(make_queue_item(2));
    queue.seal();
    let out = queue.pop(&cancel).expect("pop should succeed after clear");
    assert_eq!(out.id, 2);
    assert!(queue.pop(&cancel).is_none());
}

#[test]
fn job_queue_reopen_accepts_new_items_after_shutdown_and_seal() {
    let queue = JobQueue::new();
    let cancel = AtomicBool::new(false);

    queue.push(make_queue_item(1));
    queue.seal();
    queue.reopen();
    assert!(!queue.is_sealed());
    assert!(!queue.is_shutdown());

    queue.push(make_queue_item(2));
    let out1 = queue.pop(&cancel).expect("pop 1 should succeed");
    assert_eq!(out1.id, 1);
    let out2 = queue.pop(&cancel).expect("pop 2 should succeed");
    assert_eq!(out2.id, 2);
}

#[test]
fn job_queue_cancel_flag_aborts_pop_even_with_pending_items() {
    let queue = JobQueue::new();
    let cancel = AtomicBool::new(false);

    queue.push(make_queue_item(1));
    cancel.store(true, Ordering::SeqCst);

    assert!(queue.pop(&cancel).is_none());
    assert_eq!(queue.len(), 1);
}
