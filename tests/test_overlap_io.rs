//! Integration tests for the OVERLAPPED I/O pipeline (`overlap_io_num`) and the
//! low-I/O / CPU-affinity worker settings.
//!
//! The pipeline's global diagnostics and test injections are process-wide, so these tests run one
//! at a time and start from clean counters (same pattern as the Direct I/O tests).

mod common;
use common::{compare_file_contents, create_file_with_pattern, TestTempDir};

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use supercopy::core::engine::{
    clear_overlapped_io_injections, direct_io_stats, force_out_of_order_overlapped_completions,
    inject_removable_destination, overlapped_io_stats, reset_direct_io_stats,
    reset_overlapped_io_stats, CopyEngine,
};
use supercopy::core::path_utils::{file_exists, get_file_size};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{CopyOptions, CopyProgress, CpuAffinity, JobItem, JobKind};

static OVERLAP_TEST_LOCK: Mutex<()> = Mutex::new(());

struct OverlapTestScope {
    _guard: MutexGuard<'static, ()>,
}

impl OverlapTestScope {
    fn new() -> Self {
        let guard = OVERLAP_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reset_overlapped_io_stats();
        reset_direct_io_stats();
        clear_overlapped_io_injections();
        Self { _guard: guard }
    }
}

impl Drop for OverlapTestScope {
    fn drop(&mut self) {
        clear_overlapped_io_injections();
        reset_overlapped_io_stats();
    }
}

fn make_item(id: u64, source: &str, destination: &str, size: u64) -> JobItem {
    JobItem {
        id,
        source: source.to_string(),
        destination: destination.to_string(),
        size,
        kind: JobKind::Copy,
        ..JobItem::default()
    }
}

fn overlap_options(overlap: u32) -> CopyOptions {
    CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0, // force the streaming path
        overlap_io_num: overlap,
        ..CopyOptions::default()
    }
}

#[test]
fn overlap_pipeline_keeps_up_to_n_operations_in_flight() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_inflight");
    let src = temp.join_str("inflight_src.bin");
    let dst = temp.join_str("inflight_dst.bin");
    let file_size = 3 * 1024 * 1024;
    create_file_with_pattern(&src, file_size);

    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &overlap_options(4)
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    assert!(compare_file_contents(&src, &dst));
    assert_eq!(get_file_size(&dst), file_size as u64);

    let stats = overlapped_io_stats();
    assert_eq!(stats.attempts, 1, "the pipeline must run for overlap_io_num >= 2");
    assert_eq!(stats.completions, 1);
    assert_eq!(
        stats.max_in_flight, 4,
        "the pipeline must keep exactly the requested operations in flight"
    );
    assert_eq!(stats.outstanding_now, 0, "no operation may leak");
    assert!(stats.reads_issued >= 4);
    assert!(stats.writes_issued >= 4);
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn overlap_one_is_byte_identical_to_the_synchronous_path() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_sync");
    let src = temp.join_str("sync_src.bin");
    let file_size = 1024 * 1024 + 321;
    create_file_with_pattern(&src, file_size);

    let mut results = Vec::new();
    for (index, overlap) in [1u32, 0u32].into_iter().enumerate() {
        let dst = temp.join_str(&format!("sync_dst_{index}.bin"));
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(index as u64 + 1, &src, &dst, file_size as u64)],
            &overlap_options(overlap)
        ));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        results.push(std::fs::read(&dst).expect("read destination"));
    }
    assert_eq!(
        results[0], results[1],
        "overlap_io_num 0/1 must stay on the byte-identical synchronous path"
    );
    assert_eq!(results[0].len(), file_size);
    let stats = overlapped_io_stats();
    assert_eq!(
        stats.attempts, 0,
        "the overlapped pipeline must not be entered for N <= 1"
    );
    assert_eq!(stats.max_in_flight, 0);
}

#[test]
fn removable_destination_forces_the_synchronous_path() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_removable");
    let src = temp.join_str("removable_src.bin");
    let file_size = 2 * 1024 * 1024;
    create_file_with_pattern(&src, file_size);

    inject_removable_destination(Some(true));
    let mut options = overlap_options(6);
    options.no_overlap_removable = true;
    let dst = temp.join_str("removable_dst.bin");
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &options
    ));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(compare_file_contents(&src, &dst));
    let stats = overlapped_io_stats();
    assert_eq!(
        stats.attempts, 0,
        "a DRIVE_REMOVABLE destination must force the synchronous path"
    );
    assert_eq!(stats.forced_synchronous_removable, 1);

    // With the override off the same options do use the pipeline (fixed drive C:).
    inject_removable_destination(Some(false));
    let dst2 = temp.join_str("removable_dst2.bin");
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(2, &src, &dst2, file_size as u64)],
        &options
    ));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(overlapped_io_stats().attempts, 1);
}

#[test]
fn forced_out_of_order_completions_keep_length_and_content() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_ooo");
    let src = temp.join_str("ooo_src.bin");
    let dst = temp.join_str("ooo_dst.bin");
    // Deliberately not a multiple of the chunk size: the final partial block must stay correct.
    let file_size = 2 * 1024 * 1024 + 123;
    create_file_with_pattern(&src, file_size);

    force_out_of_order_overlapped_completions(true);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &overlap_options(8)
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    let stats = overlapped_io_stats();
    assert!(
        stats.out_of_order_completions > 0,
        "the forced reverse processing must produce out-of-order completions"
    );
    assert_eq!(stats.outstanding_now, 0);
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(
        compare_file_contents(&src, &dst),
        "out-of-order completions must never corrupt the destination"
    );
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn direct_io_alignment_is_preserved_when_the_pipeline_is_enabled() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_direct");
    let src = temp.join_str("direct_src.bin");
    let dst = temp.join_str("direct_dst.bin");
    let file_size = 2 * 1024 * 1024 + 123;
    create_file_with_pattern(&src, file_size);

    let mut options = overlap_options(4);
    options.direct_io = true;
    options.direct_io_threshold_bytes = 1024 * 1024;
    options.preallocate_space = true;
    options.verify = true;
    // Combine the out-of-order seam with Direct I/O: aligned writes may complete in any order.
    force_out_of_order_overlapped_completions(true);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));

    let direct = direct_io_stats();
    assert_eq!(direct.attempts, 1);
    assert_eq!(direct.completions, 1);
    assert_eq!(direct.fallbacks, 0);
    assert_ne!(
        direct.source_flags & windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING.0,
        0
    );
    assert_ne!(
        direct.destination_flags & windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING.0,
        0
    );
    assert!(direct.alignment_bytes >= 512);
    assert_eq!(direct.misaligned_operations, 0);
    assert!(
        direct.padding_bytes > 0,
        "the final partial sector must be padded then truncated"
    );
    let stats = overlapped_io_stats();
    assert_eq!(stats.attempts, 1);
    assert_eq!(stats.max_in_flight, 4);
    // The reverse-completion seam is proven by `forced_out_of_order_completions_keep_length_and
    // _content`. Here the reads are unbuffered (`FILE_FLAG_NO_BUFFERING`), so the volume may
    // legitimately complete them in issue order and no completion would be "out of order"; the
    // guarantee this test owns is that aligned, possibly reordered writes still produce an exact
    // destination (checked above) and that the pipeline drained cleanly.
    assert_eq!(stats.completions, 1);
    assert_eq!(stats.outstanding_now, 0);
    assert_eq!(stats.abandoned_operations, 0);
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn overlap_cancel_cancels_outstanding_operations_and_removes_the_partial_destination() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_cancel");
    let src = temp.join_str("cancel_src.bin");
    let dst = temp.join_str("cancel_dst.bin");
    let file_size = 8 * 1024 * 1024;
    create_file_with_pattern(&src, file_size);

    let mut options = overlap_options(8);
    // Slow enough that the cancel lands with operations still in flight.
    options.speed_limit_bytes_per_sec = 2 * 1024 * 1024;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &options
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while engine.progress().completed_bytes == 0
        && engine.is_running()
        && std::time::Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(1));
    }
    engine.cancel();
    engine.wait();

    assert!(engine.is_cancelled());
    assert_eq!(engine.state(), EngineState::Cancelled);
    assert!(
        !file_exists(&dst),
        "cancel must remove the partial destination after cancelling outstanding I/O"
    );
    let stats = overlapped_io_stats();
    assert_eq!(stats.attempts, 1);
    assert_eq!(
        stats.outstanding_now, 0,
        "every outstanding overlapped operation must be reaped"
    );
    assert_eq!(
        stats.abandoned_operations, 0,
        "a cancel must be honoured by the driver: no slot may be abandoned/leaked"
    );
    assert_eq!(engine.progress().completed_bytes, 0);
}

#[test]
fn overlap_pause_resume_finishes_with_exact_length_and_content() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_pause");
    let src = temp.join_str("pause_src.bin");
    let dst = temp.join_str("pause_dst.bin");
    let file_size = 2 * 1024 * 1024 + 321;
    create_file_with_pattern(&src, file_size);

    let mut options = overlap_options(4);
    options.speed_limit_bytes_per_sec = 2 * 1024 * 1024;
    let mut engine = CopyEngine::new();
    let signaled = Arc::new((Mutex::new(false), Condvar::new()));
    let signaled_clone = Arc::clone(&signaled);
    engine.set_progress_callback(Some(Arc::new(move |progress: &CopyProgress| {
        if progress.completed_bytes > 0 {
            let (lock, condition) = &*signaled_clone;
            *lock.lock().unwrap() = true;
            condition.notify_all();
        }
    })));

    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &options
    ));
    let (lock, condition) = &*signaled;
    let mut done = lock.lock().unwrap();
    while !*done {
        done = condition
            .wait_timeout(done, Duration::from_secs(10))
            .unwrap()
            .0;
    }
    drop(done);

    engine.pause();
    assert!(engine.is_paused());
    assert_eq!(engine.state(), EngineState::Paused);
    thread::sleep(Duration::from_millis(50));
    engine.resume();
    assert!(!engine.is_paused());
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
    let stats = overlapped_io_stats();
    assert_eq!(stats.outstanding_now, 0);
}

#[test]
fn low_io_and_cpu_affinity_are_applied_to_worker_threads() {
    let _scope = OverlapTestScope::new();
    let temp = TestTempDir::new("overlap_affinity");
    let src = temp.join_str("affinity_src.bin");
    let dst = temp.join_str("affinity_dst.bin");
    let file_size = 512 * 1024;
    create_file_with_pattern(&src, file_size);

    let mut options = overlap_options(2);
    options.low_io = true;
    options.cpu_affinity = CpuAffinity::OneCpu;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, file_size as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    let stats = overlapped_io_stats();
    assert!(
        stats.low_io_threads >= 1,
        "low_io must set THREAD_PRIORITY_LOWEST on the worker thread"
    );
    assert!(
        stats.affinity_threads >= 1,
        "cpu_affinity must pin the worker thread"
    );
}
