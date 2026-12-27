//! Parallel copy/move engine ??port of `src/core/CopyEngine.cpp`.
//!
//! Threading contract (unchanged from the C++ implementation):
//! - [`CopyEngine::start`] creates the bounded worker pool and returns; workers run until the
//!   queue is drained, the run is cancelled, or every item is terminal.
//! - [`CopyEngine::wait`]/[`CopyEngine::wait_for`] must be called from the owner (UI) thread and
//!   never from inside a user callback; blocking the owner while a worker waits for a conflict
//!   answer would deadlock.
//! - Callbacks may run concurrently on several worker threads (and synchronously on the owner
//!   thread for forced progress updates). The UI layer must marshal them with `PostMessage`.
//! - Cancel is an atomic flag checked per chunk; pause is a manual-reset event. On cancel the
//!   partial destination file is removed and the item is classified Cancelled (DESIGN.md 7.5).

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    DuplicateHandle, GetLastError, BOOL, BOOLEAN, DUPLICATE_SAME_ACCESS, ERROR_ACCESS_DENIED,
    ERROR_ALREADY_EXISTS, ERROR_LOCK_VIOLATION, ERROR_CRC, ERROR_DISK_FULL, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_NOT_SUPPORTED,
    ERROR_OPERATION_ABORTED, ERROR_PATH_NOT_FOUND, ERROR_READ_FAULT, ERROR_SHARING_VIOLATION,
    ERROR_SUCCESS, ERROR_WRITE_FAULT, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, CreateFileW, DeleteFileW, FileDispositionInfo, FindFirstFileW, FindNextFileW,
    FlushFileBuffers, GetDiskFreeSpaceW, GetDriveTypeW, GetFileAttributesW, GetFileSizeEx,
    GetVolumePathNameW, MoveFileExW, ReadFile, RemoveDirectoryW, SetEndOfFile, SetFileAttributesW,
    SetFileInformationByHandle, SetFilePointerEx, WriteFile, CREATE_ALWAYS, CREATE_NEW, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_SPARSE_FILE, FILE_BEGIN, FILE_DISPOSITION_INFO,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, LPPROGRESS_ROUTINE_CALLBACK_REASON,
    MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, MOVE_FILE_FLAGS, OPEN_EXISTING,
    WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, ResetEvent, SetEvent,
    SetThreadPriority, Sleep, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    THREAD_PRIORITY_LOWEST, THREAD_TERMINATE,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE,
};
use windows::Win32::System::IO::{
    CancelIoEx, CancelSynchronousIo, GetOverlappedResult, OVERLAPPED,
};

use crate::core::conflict::resolve_conflict_ext;
use crate::core::handle::{format_error_message, last_error_code, ScopedFindHandle, ScopedHandle};
use crate::core::metadata::{
    clear_read_only, copy_attributes, copy_metadata_by_handles, copy_security_info,
    copy_timestamps, get_attributes, get_timestamps, set_attributes, set_timestamp_1980,
};
use crate::core::path_utils::{
    combine_path, create_link_copy, delete_link_only, describe_link_copy_error, directory_exists,
    ensure_directory_exists, file_exists, from_wide, get_file_name, get_file_size,
    get_parent_directory, is_cloud_placeholder_attributes, is_remote_url, is_reparse_point,
    is_same_path, is_same_path_syntactic, is_same_reparse_point, is_same_volume,
    probe_file_attributes_ex, strip_extended_prefix, to_extended_path, to_wide, wide_ptr,
};
use crate::core::queue::JobQueue;
use crate::core::remote::ssh::sftp::SftpClient;
use crate::core::remote::{FtpClient, NfsClient, RemoteEndpoint};
use crate::core::state_machine::{EngineState, StateChangeCallback, StateMachineHarness};
use crate::core::types::{
    CloudPlaceholderPolicy, ConflictCallback, ConflictResolution, CopyOptions, CopyProgress,
    ItemState, ItemStatusCallback, JobItem, JobKind, ProgressCallback, SymlinkPolicy,
    TransferMode, VerifyErrorAction,
};

/// Failure details collected from the worker threads so the main UI can show *why* a run
/// failed. Cleared by the UI at the start of every run and read when the run ends.
static FAILURE_DETAILS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn record_failure_detail(source: &str, message: &str) {
    if let Ok(mut list) = FAILURE_DETAILS.lock() {
        if list.len() < 200 {
            let line = crate::core::remote::mask_url_password(&format!(
                "{} \u{2014} {}",
                get_file_name(source),
                message.replace(['\r', '\n'], " ")
            ));
            if !list.contains(&line) {
                list.push(line);
            }
        }
    }
}

/// Clears the collected failure details (call before starting a run).
pub fn clear_failure_details() {
    if let Ok(mut list) = FAILURE_DETAILS.lock() {
        list.clear();
    }
}

/// Returns the collected failure details (one line per failed item).
pub fn failure_details() -> Vec<String> {
    FAILURE_DETAILS.lock().map(|l| l.clone()).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Direct I/O (FILE_FLAG_NO_BUFFERING) support
// ---------------------------------------------------------------------------------------------

/// Smallest sector size the engine accepts from `GetDiskFreeSpaceW`; anything smaller is treated
/// as "the volume cannot be queried" so the copy stays buffered instead of guessing.
const MIN_DIRECT_IO_SECTOR_BYTES: u32 = 512;
/// Largest sector size the engine accepts (`GetDiskFreeSpaceW` reports 512 or 4096 in practice;
/// 64 KiB clusters exist for very large volumes).
const MAX_DIRECT_IO_SECTOR_BYTES: u32 = 64 * 1024;

/// Snapshot of the unbuffered (Direct I/O) path's latest activity.
///
/// The copy engine updates these counters only when [`CopyOptions::direct_io`] selects the
/// unbuffered path, so a default run leaves them untouched. They let the diagnostic log and the
/// integration tests prove that `FILE_FLAG_NO_BUFFERING` really reached `CreateFileW`, that the
/// sector size came from the volume (`GetDiskFreeSpaceW`) rather than a hard-coded value, that
/// buffers/offsets/lengths stayed sector-aligned, and how often the buffered fallback ran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectIoStats {
    /// Unbuffered copy attempts started.
    pub attempts: u64,
    /// Attempts that completed through the unbuffered path.
    pub completions: u64,
    /// Attempts that returned to the buffered path.
    pub fallbacks: u64,
    /// `CreateFileW` flags used for the last unbuffered source open.
    pub source_flags: u32,
    /// `CreateFileW` flags used for the last unbuffered destination open.
    pub destination_flags: u32,
    /// Sector size queried for the source volume (0 when unavailable).
    pub source_sector_bytes: u32,
    /// Sector size queried for the destination volume (0 when unavailable).
    pub destination_sector_bytes: u32,
    /// Alignment applied to buffers, file offsets and transfer lengths.
    pub alignment_bytes: u32,
    /// Unaligned buffer/offset/length operations observed on the unbuffered path.
    pub misaligned_operations: u64,
    /// Zero-padding bytes written for the final partial sector.
    pub padding_bytes: u64,
    /// Win32 error that triggered the last fallback.
    pub last_fallback_error: u32,
}

struct DirectIoCounters {
    attempts: AtomicU64,
    completions: AtomicU64,
    fallbacks: AtomicU64,
    source_flags: AtomicU32,
    destination_flags: AtomicU32,
    source_sector_bytes: AtomicU32,
    destination_sector_bytes: AtomicU32,
    alignment_bytes: AtomicU32,
    misaligned_operations: AtomicU64,
    padding_bytes: AtomicU64,
    last_fallback_error: AtomicU32,
}

impl DirectIoCounters {
    const fn new() -> Self {
        Self {
            attempts: AtomicU64::new(0),
            completions: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            source_flags: AtomicU32::new(0),
            destination_flags: AtomicU32::new(0),
            source_sector_bytes: AtomicU32::new(0),
            destination_sector_bytes: AtomicU32::new(0),
            alignment_bytes: AtomicU32::new(0),
            misaligned_operations: AtomicU64::new(0),
            padding_bytes: AtomicU64::new(0),
            last_fallback_error: AtomicU32::new(0),
        }
    }

    fn reset(&self) {
        self.attempts.store(0, Ordering::SeqCst);
        self.completions.store(0, Ordering::SeqCst);
        self.fallbacks.store(0, Ordering::SeqCst);
        self.source_flags.store(0, Ordering::SeqCst);
        self.destination_flags.store(0, Ordering::SeqCst);
        self.source_sector_bytes.store(0, Ordering::SeqCst);
        self.destination_sector_bytes.store(0, Ordering::SeqCst);
        self.alignment_bytes.store(0, Ordering::SeqCst);
        self.misaligned_operations.store(0, Ordering::SeqCst);
        self.padding_bytes.store(0, Ordering::SeqCst);
        self.last_fallback_error.store(0, Ordering::SeqCst);
    }

    fn snapshot(&self) -> DirectIoStats {
        DirectIoStats {
            attempts: self.attempts.load(Ordering::SeqCst),
            completions: self.completions.load(Ordering::SeqCst),
            fallbacks: self.fallbacks.load(Ordering::SeqCst),
            source_flags: self.source_flags.load(Ordering::SeqCst),
            destination_flags: self.destination_flags.load(Ordering::SeqCst),
            source_sector_bytes: self.source_sector_bytes.load(Ordering::SeqCst),
            destination_sector_bytes: self.destination_sector_bytes.load(Ordering::SeqCst),
            alignment_bytes: self.alignment_bytes.load(Ordering::SeqCst),
            misaligned_operations: self.misaligned_operations.load(Ordering::SeqCst),
            padding_bytes: self.padding_bytes.load(Ordering::SeqCst),
            last_fallback_error: self.last_fallback_error.load(Ordering::SeqCst),
        }
    }
}

static DIRECT_IO_COUNTERS: DirectIoCounters = DirectIoCounters::new();

/// Returns the latest Direct I/O diagnostics snapshot (see [`DirectIoStats`]).
pub fn direct_io_stats() -> DirectIoStats {
    DIRECT_IO_COUNTERS.snapshot()
}

/// Clears the Direct I/O diagnostics counters (used by tests and before a diagnostic run).
pub fn reset_direct_io_stats() {
    DIRECT_IO_COUNTERS.reset();
}

// ---------------------------------------------------------------------------------------------
// Overlapped I/O pipeline support (overlap_io_num)
// ---------------------------------------------------------------------------------------------

/// Snapshot of the OVERLAPPED (`FILE_FLAG_OVERLAPPED`) pipeline's activity.
///
/// The pipeline only runs when `overlap_io_num >= 2`; `N <= 1` keeps the historical synchronous
/// path, so a default run leaves these counters untouched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlappedIoStats {
    /// Pipeline attempts started.
    pub attempts: u64,
    /// Attempts that completed through the pipeline.
    pub completions: u64,
    /// Attempts that returned to the synchronous path (e.g. alignment or removable drive).
    pub fallbacks: u64,
    /// Highest number of operations simultaneously in flight.
    pub max_in_flight: u32,
    /// Operations in flight right now (must be 0 after the run).
    pub outstanding_now: u32,
    /// Completions processed while an older operation was still outstanding.
    pub out_of_order_completions: u64,
    /// Runs forced to the synchronous path because the destination is removable.
    pub forced_synchronous_removable: u64,
    /// Overlapped reads issued.
    pub reads_issued: u64,
    /// Overlapped writes issued.
    pub writes_issued: u64,
    /// Worker threads that received `THREAD_PRIORITY_LOWEST` for `low_io`.
    pub low_io_threads: u64,
    /// Worker threads the OS actually pinned for `cpu_affinity` (a refused mask is not counted).
    pub affinity_threads: u64,
    /// Last Win32 error observed by the pipeline (0 when none).
    pub last_error: u32,
    /// Outstanding operations whose completion event never fired before the drain timeout.
    ///
    /// Their `OVERLAPPED` block and buffer are intentionally leaked (the kernel still owns them);
    /// a non-zero value means a driver was stuck, not a transfer failure.
    pub abandoned_operations: u64,
}

struct OverlappedIoCounters {
    attempts: AtomicU64,
    completions: AtomicU64,
    fallbacks: AtomicU64,
    max_in_flight: AtomicU32,
    outstanding_now: AtomicU32,
    out_of_order_completions: AtomicU64,
    forced_synchronous_removable: AtomicU64,
    reads_issued: AtomicU64,
    writes_issued: AtomicU64,
    low_io_threads: AtomicU64,
    affinity_threads: AtomicU64,
    last_error: AtomicU32,
    abandoned_operations: AtomicU64,
}

impl OverlappedIoCounters {
    const fn new() -> Self {
        Self {
            attempts: AtomicU64::new(0),
            completions: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            max_in_flight: AtomicU32::new(0),
            outstanding_now: AtomicU32::new(0),
            out_of_order_completions: AtomicU64::new(0),
            forced_synchronous_removable: AtomicU64::new(0),
            reads_issued: AtomicU64::new(0),
            writes_issued: AtomicU64::new(0),
            low_io_threads: AtomicU64::new(0),
            affinity_threads: AtomicU64::new(0),
            last_error: AtomicU32::new(0),
            abandoned_operations: AtomicU64::new(0),
        }
    }

    fn reset(&self) {
        self.attempts.store(0, Ordering::SeqCst);
        self.completions.store(0, Ordering::SeqCst);
        self.fallbacks.store(0, Ordering::SeqCst);
        self.max_in_flight.store(0, Ordering::SeqCst);
        self.outstanding_now.store(0, Ordering::SeqCst);
        self.out_of_order_completions.store(0, Ordering::SeqCst);
        self.forced_synchronous_removable.store(0, Ordering::SeqCst);
        self.reads_issued.store(0, Ordering::SeqCst);
        self.writes_issued.store(0, Ordering::SeqCst);
        self.low_io_threads.store(0, Ordering::SeqCst);
        self.affinity_threads.store(0, Ordering::SeqCst);
        self.last_error.store(0, Ordering::SeqCst);
        self.abandoned_operations.store(0, Ordering::SeqCst);
    }

    fn snapshot(&self) -> OverlappedIoStats {
        OverlappedIoStats {
            attempts: self.attempts.load(Ordering::SeqCst),
            completions: self.completions.load(Ordering::SeqCst),
            fallbacks: self.fallbacks.load(Ordering::SeqCst),
            max_in_flight: self.max_in_flight.load(Ordering::SeqCst),
            outstanding_now: self.outstanding_now.load(Ordering::SeqCst),
            out_of_order_completions: self.out_of_order_completions.load(Ordering::SeqCst),
            forced_synchronous_removable: self.forced_synchronous_removable.load(Ordering::SeqCst),
            reads_issued: self.reads_issued.load(Ordering::SeqCst),
            writes_issued: self.writes_issued.load(Ordering::SeqCst),
            low_io_threads: self.low_io_threads.load(Ordering::SeqCst),
            affinity_threads: self.affinity_threads.load(Ordering::SeqCst),
            last_error: self.last_error.load(Ordering::SeqCst),
            abandoned_operations: self.abandoned_operations.load(Ordering::SeqCst),
        }
    }

    fn operation_started(&self) {
        let outstanding = self.outstanding_now.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight
            .fetch_max(outstanding, Ordering::SeqCst);
    }

    fn operation_finished(&self) {
        // A saturating decrement keeps a buggy drain from wrapping the diagnostic gauge.
        let _ = self
            .outstanding_now
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                value.checked_sub(1)
            });
    }
}

static OVERLAPPED_IO_COUNTERS: OverlappedIoCounters = OverlappedIoCounters::new();

/// Returns the latest OVERLAPPED-pipeline diagnostics snapshot.
pub fn overlapped_io_stats() -> OverlappedIoStats {
    OVERLAPPED_IO_COUNTERS.snapshot()
}

/// Clears the OVERLAPPED-pipeline diagnostics counters.
pub fn reset_overlapped_io_stats() {
    OVERLAPPED_IO_COUNTERS.reset();
}

/// 0 = query the real volume, 1 = pretend the destination is removable, 2 = pretend it is fixed.
static INJECTED_DRIVE_REMOVABLE: AtomicU32 = AtomicU32::new(0);
/// When set, ready completions are processed newest-issued first (out-of-order test seam).
static FORCE_OUT_OF_ORDER_COMPLETIONS: AtomicBool = AtomicBool::new(false);

static FTP_RESUME_UPLOADS: AtomicBool = AtomicBool::new(false);

/// Enables resumable FTP uploads (SIZE + REST). The setting is off by default because resuming
/// into an unrelated pre-existing remote file would append data.
pub fn set_ftp_resume_uploads(enabled: bool) {
    FTP_RESUME_UPLOADS.store(enabled, Ordering::Relaxed);
}

fn ftp_resume_uploads() -> bool {
    FTP_RESUME_UPLOADS.load(Ordering::Relaxed)
}

/// Test seam: overrides the destination drive-type check used by `no_overlap_removable`.
#[doc(hidden)]
pub fn inject_removable_destination(removable: Option<bool>) {
    INJECTED_DRIVE_REMOVABLE.store(
        match removable {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        },
        Ordering::SeqCst,
    );
}

/// Test seam: processes already-signalled completions newest-first, so completion order differs
/// from issue order and the correctness of the pipeline is exercised.
#[doc(hidden)]
pub fn force_out_of_order_overlapped_completions(enabled: bool) {
    FORCE_OUT_OF_ORDER_COMPLETIONS.store(enabled, Ordering::SeqCst);
}

/// Clears all OVERLAPPED-pipeline test injections.
#[doc(hidden)]
pub fn clear_overlapped_io_injections() {
    INJECTED_DRIVE_REMOVABLE.store(0, Ordering::SeqCst);
    FORCE_OUT_OF_ORDER_COMPLETIONS.store(false, Ordering::SeqCst);
}

/// Item id whose next streamed chunk should cancel the run (0 = off).
///
/// This is a deterministic integration-test seam: the worker cancels itself immediately after the
/// first chunk of that item reaches the destination, so cancel/partial-cleanup tests never depend
/// on wall-clock polling or machine load.
static CANCEL_AFTER_FIRST_CHUNK_ITEM: AtomicU64 = AtomicU64::new(0);

/// Arms a deterministic cancel after the next chunk of `item_id` is written (test seam).
#[doc(hidden)]
pub fn arm_cancel_after_first_chunk(item_id: u64) {
    CANCEL_AFTER_FIRST_CHUNK_ITEM.store(item_id, Ordering::SeqCst);
}

/// Disarms [`arm_cancel_after_first_chunk`].
#[doc(hidden)]
pub fn clear_cancel_after_first_chunk() {
    CANCEL_AFTER_FIRST_CHUNK_ITEM.store(0, Ordering::SeqCst);
}

/// Snapshot of how the `verify_perfect` option selected the verification strategy.
///
/// * `perfect_source_rechecks` — `verify_perfect = true`: source and destination are both re-read.
/// * `streamed_hash_compares` — `verify_perfect = false`: the source hash recorded while copying is
///   compared with the destination hash (the source is not re-read).
/// * `full_verify_fallbacks` — non-perfect mode where no streaming hash was available (e.g. the
///   `CopyFileEx` small-file path), so the full re-read verification ran instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerifyModeStats {
    pub perfect_source_rechecks: u64,
    pub streamed_hash_compares: u64,
    pub full_verify_fallbacks: u64,
    pub source_hashes_recorded: u64,
}

struct VerifyModeCounters {
    perfect_source_rechecks: AtomicU64,
    streamed_hash_compares: AtomicU64,
    full_verify_fallbacks: AtomicU64,
    source_hashes_recorded: AtomicU64,
}

impl VerifyModeCounters {
    const fn new() -> Self {
        Self {
            perfect_source_rechecks: AtomicU64::new(0),
            streamed_hash_compares: AtomicU64::new(0),
            full_verify_fallbacks: AtomicU64::new(0),
            source_hashes_recorded: AtomicU64::new(0),
        }
    }

    fn reset(&self) {
        self.perfect_source_rechecks.store(0, Ordering::SeqCst);
        self.streamed_hash_compares.store(0, Ordering::SeqCst);
        self.full_verify_fallbacks.store(0, Ordering::SeqCst);
        self.source_hashes_recorded.store(0, Ordering::SeqCst);
    }

    fn snapshot(&self) -> VerifyModeStats {
        VerifyModeStats {
            perfect_source_rechecks: self.perfect_source_rechecks.load(Ordering::SeqCst),
            streamed_hash_compares: self.streamed_hash_compares.load(Ordering::SeqCst),
            full_verify_fallbacks: self.full_verify_fallbacks.load(Ordering::SeqCst),
            source_hashes_recorded: self.source_hashes_recorded.load(Ordering::SeqCst),
        }
    }
}

static VERIFY_MODE_COUNTERS: VerifyModeCounters = VerifyModeCounters::new();

/// Returns the verification-strategy diagnostics snapshot (see [`VerifyModeStats`]).
pub fn verify_mode_stats() -> VerifyModeStats {
    VERIFY_MODE_COUNTERS.snapshot()
}

/// Clears the verification-strategy diagnostics counters.
pub fn reset_verify_mode_stats() {
    VERIFY_MODE_COUNTERS.reset();
}

/// `DRIVE_REMOVABLE` from `winbase.h` (the binding for the constant needs an extra feature).
const DRIVE_REMOVABLE_TYPE: u32 = 2;

/// True when the destination path lives on a removable drive (SD card, USB stick).
fn destination_is_removable(destination: &str) -> bool {
    match INJECTED_DRIVE_REMOVABLE.load(Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let root = crate::core::fs_extra::volume_root(destination);
    if root.is_empty() {
        return false;
    }
    let wide = to_wide(&root);
    // SAFETY: the root path is NUL-terminated.
    unsafe { GetDriveTypeW(wide_ptr(&wide)) == DRIVE_REMOVABLE_TYPE }
}

/// Stage of the unbuffered copy at which [`inject_direct_io_failure`] synthesizes a Win32 error.
///
/// Public only so integration tests can prove the buffered fallback without needing a real
/// alignment-broken volume; production code never calls the injection helpers.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum DirectIoFailureStage {
    /// The source `CreateFileW` with `FILE_FLAG_NO_BUFFERING`.
    SourceOpen = 1,
    /// The destination `CreateFileW` with `FILE_FLAG_NO_BUFFERING`.
    DestinationOpen = 2,
    /// The first unbuffered read.
    FirstRead = 3,
    /// The first unbuffered write.
    FirstWrite = 4,
    /// The second (or later) unbuffered read.
    SecondRead = 5,
    /// The second (or later) unbuffered write.
    SecondWrite = 6,
}

static INJECTED_DIRECT_IO_STAGE: AtomicU32 = AtomicU32::new(0);
static INJECTED_DIRECT_IO_CODE: AtomicU32 = AtomicU32::new(0);

/// Makes the next unbuffered copy fail once at `stage` with `error_code`
/// (a one-shot fault injection for integration tests; see [`DirectIoFailureStage`]).
#[doc(hidden)]
pub fn inject_direct_io_failure(stage: DirectIoFailureStage, error_code: u32) {
    INJECTED_DIRECT_IO_CODE.store(error_code, Ordering::SeqCst);
    INJECTED_DIRECT_IO_STAGE.store(stage as u32, Ordering::SeqCst);
}

/// Removes any pending [`inject_direct_io_failure`] fault.
#[doc(hidden)]
pub fn clear_direct_io_failure_injection() {
    INJECTED_DIRECT_IO_STAGE.store(0, Ordering::SeqCst);
    INJECTED_DIRECT_IO_CODE.store(0, Ordering::SeqCst);
}

fn take_injected_direct_io_failure(stage: DirectIoFailureStage) -> Option<u32> {
    if INJECTED_DIRECT_IO_STAGE.load(Ordering::SeqCst) == stage as u32 {
        let code = INJECTED_DIRECT_IO_CODE.load(Ordering::SeqCst);
        INJECTED_DIRECT_IO_STAGE.store(0, Ordering::SeqCst);
        return Some(code);
    }
    None
}

/// True when `error_code` means "this volume/driver cannot honour the requested unbuffered
/// alignment", which is the only condition that silently falls back to the buffered path.
fn is_direct_io_alignment_error(error_code: u32) -> bool {
    error_code == ERROR_INVALID_PARAMETER.0
        || error_code == ERROR_NOT_SUPPORTED.0
        || error_code == ERROR_INVALID_FUNCTION.0
}

fn is_valid_sector_size(bytes_per_sector: u32) -> bool {
    (MIN_DIRECT_IO_SECTOR_BYTES..=MAX_DIRECT_IO_SECTOR_BYTES).contains(&bytes_per_sector)
        && bytes_per_sector.is_power_of_two()
}

/// Rounds `value` up to the next multiple of `alignment` (a power of two).
fn align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 {
        return None;
    }
    let mask = alignment - 1;
    value.checked_add(mask).map(|rounded| rounded & !mask)
}

/// `usize` variant of [`align_up_u64`].
fn align_up_usize(value: usize, alignment: usize) -> Option<usize> {
    if alignment == 0 {
        return None;
    }
    let mask = alignment - 1;
    value.checked_add(mask).map(|rounded| rounded & !mask)
}

/// Alignment/length plan for one unbuffered copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectIoPlan {
    /// Alignment (bytes) for the buffer address, file offsets and transfer lengths.
    alignment: usize,
    /// Aligned read/write unit (always a multiple of `alignment`).
    chunk_bytes: usize,
    source_sector_bytes: u32,
    destination_sector_bytes: u32,
}

/// Result of one unbuffered copy attempt.
enum DirectIoOutcome {
    /// The item is terminal (success or a failure that has already been classified).
    Finished(bool),
    /// The volume could not honour unbuffered alignment; the buffered path must copy the item.
    Fallback,
}

/// Phase of one slot in the OVERLAPPED pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlappedSlotPhase {
    Idle,
    Reading,
    Writing,
}

/// One in-flight slot: its own buffer, event and `OVERLAPPED` block.
///
/// Stored behind `Box<OverlappedSlot>` inside `Vec<Option<Box<OverlappedSlot>>>` so the address of
/// `overlapped` (and `raw`) stays pinned for the kernel even if the slot must be abandoned via
/// `std::mem::forget` on a stuck driver timeout.
struct OverlappedSlot {
    /// Raw allocation; the aligned window starts at `aligned_start` (Direct I/O alignment).
    raw: Vec<u8>,
    aligned_start: usize,
    event: ScopedHandle,
    overlapped: OVERLAPPED,
    phase: OverlappedSlotPhase,
    offset: u64,
    /// Length requested from the source (a multiple of the direct alignment for the final block).
    request_len: usize,
    /// Real source bytes in this block (padding excluded).
    actual: usize,
    /// Bytes written for this block (identical to `actual` on the buffered path).
    padded: usize,
    /// Monotonic issue order, used for the out-of-order diagnostics.
    issue_seq: u64,
}

/// Starts one overlapped read. `ERROR_IO_PENDING` means "in flight", not failure.
fn start_overlapped_read(
    source: HANDLE,
    slot: &mut OverlappedSlot,
    offset: u64,
    request_len: usize,
) -> Result<(), u32> {
    // SAFETY: resetting the event and zeroing the OVERLAPPED status fields before reuse is the
    // documented contract for reusing an OVERLAPPED structure.
    unsafe {
        let _ = ResetEvent(slot.event.get());
    }
    slot.overlapped.Internal = 0;
    slot.overlapped.InternalHigh = 0;
    // Writing the Offset/OffsetHigh union member is the documented way to set a file offset for
    // an overlapped operation (only reads from a union need `unsafe`).
    slot.overlapped.Anonymous.Anonymous.Offset = offset as u32;
    slot.overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    slot.overlapped.hEvent = slot.event.get();
    slot.offset = offset;
    slot.request_len = request_len;
    let buffer = &mut slot.raw[slot.aligned_start..slot.aligned_start + request_len];
    // SAFETY: the buffer and OVERLAPPED block live in a heap-pinned Box<OverlappedSlot> until
    // completion (or deliberate leak on timeout). Passing `None` for lpNumberOfBytesRead avoids
    // handing a stack pointer to an asynchronous ERROR_IO_PENDING operation; the transferred byte
    // count is read from GetOverlappedResult.
    match unsafe { ReadFile(source, Some(buffer), None, Some(&mut slot.overlapped)) } {
        Ok(()) => Ok(()),
        Err(_) => {
            let error = last_error_code();
            if error == ERROR_IO_PENDING.0 {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// Starts the overlapped write for a slot whose read completed (`padded` bytes from the window).
fn start_overlapped_write(destination: HANDLE, slot: &mut OverlappedSlot) -> Result<(), u32> {
    // SAFETY: see `start_overlapped_read`; the same OVERLAPPED block is reused for the write.
    unsafe {
        let _ = ResetEvent(slot.event.get());
    }
    slot.overlapped.Internal = 0;
    slot.overlapped.InternalHigh = 0;
    // Writing the Offset/OffsetHigh union member is safe; only reading a union field is unsafe.
    slot.overlapped.Anonymous.Anonymous.Offset = slot.offset as u32;
    slot.overlapped.Anonymous.Anonymous.OffsetHigh = (slot.offset >> 32) as u32;
    slot.overlapped.hEvent = slot.event.get();
    let buffer = &slot.raw[slot.aligned_start..slot.aligned_start + slot.padded];
    // SAFETY: buffer and OVERLAPPED stay alive in the heap-pinned Box<OverlappedSlot> until
    // completion. Pass `None` for lpNumberOfBytesWritten so no stack pointer escapes on
    // ERROR_IO_PENDING; GetOverlappedResult returns the actual count.
    match unsafe { WriteFile(destination, Some(buffer), None, Some(&mut slot.overlapped)) } {
        Ok(()) => Ok(()),
        Err(_) => {
            let error = last_error_code();
            if error == ERROR_IO_PENDING.0 {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// Builds the Direct I/O plan for a file of `available_size` bytes using a `buffer_bytes`-sized
/// worker buffer. Returns `None` when the volume sector sizes are unusable (the caller then keeps
/// the buffered path).
fn plan_direct_io(
    buffer_bytes: usize,
    available_size: u64,
    source_sector_bytes: u32,
    destination_sector_bytes: u32,
) -> Option<DirectIoPlan> {
    if available_size == 0
        || !is_valid_sector_size(source_sector_bytes)
        || !is_valid_sector_size(destination_sector_bytes)
    {
        return None;
    }
    // Reads must satisfy the source sector, writes the destination sector. Both are powers of two,
    // so the larger value satisfies both.
    let alignment = source_sector_bytes.max(destination_sector_bytes) as usize;
    let chunk_bytes = align_up_usize(buffer_bytes.max(alignment), alignment)?;
    Some(DirectIoPlan {
        alignment,
        chunk_bytes,
        source_sector_bytes,
        destination_sector_bytes,
    })
}

/// Strips the `\\?\` / `\\?\UNC\` prefix so the root path can be handed to `GetDiskFreeSpaceW`.
fn plain_volume_root(volume_root: &str) -> String {
    if let Some(rest) = volume_root.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = volume_root.strip_prefix("\\\\?\\") {
        rest.to_owned()
    } else {
        volume_root.to_owned()
    }
}

/// Derives a plain volume root (`C:\` or `\\server\share\`) from an absolute path without touching
/// the filesystem; used only when `GetVolumePathNameW` cannot resolve the path.
fn volume_root_hint(extended_path: &str) -> Option<String> {
    if let Some(rest) = extended_path.strip_prefix("\\\\?\\UNC\\") {
        let mut parts = rest.splitn(3, '\\');
        let server = parts.next()?;
        let share = parts.next()?;
        return Some(format!("\\\\{server}\\{share}\\"));
    }
    if let Some(rest) = extended_path.strip_prefix("\\\\?\\") {
        let mut chars = rest.chars();
        let drive = chars.next()?;
        let colon = chars.next()?;
        if colon == ':' {
            return Some(format!("{drive}:\\"));
        }
        return None;
    }
    if let Some(rest) = extended_path.strip_prefix("\\\\") {
        let mut parts = rest.splitn(3, '\\');
        let server = parts.next()?;
        let share = parts.next()?;
        return Some(format!("\\\\{server}\\{share}\\"));
    }
    let mut chars = extended_path.chars();
    let drive = chars.next()?;
    let colon = chars.next()?;
    if colon == ':' {
        return Some(format!("{drive}:\\"));
    }
    None
}

/// Returns the sector size of the volume that contains `path`, queried through
/// `GetVolumePathNameW` + `GetDiskFreeSpaceW`; `0` means "unknown" (the copy then stays buffered).
pub fn volume_sector_size_for_path(path: &str) -> u32 {
    if path.is_empty() {
        return 0;
    }
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    let mut volume_buffer = [0u16; 261];
    // SAFETY: `wide` is NUL-terminated and `volume_buffer` is a valid mutable buffer.
    let volume_root = if unsafe { GetVolumePathNameW(wide_ptr(&wide), &mut volume_buffer) }.is_ok() {
        plain_volume_root(&from_wide(&volume_buffer))
    } else {
        String::new()
    };
    // The destination file may not exist yet; only then derive the root syntactically.
    let volume_root = if volume_root.is_empty() {
        volume_root_hint(&extended).unwrap_or_default()
    } else {
        volume_root
    };
    if volume_root.is_empty() {
        return 0;
    }

    let root_wide = to_wide(&volume_root);
    let mut sectors_per_cluster = 0u32;
    let mut bytes_per_sector = 0u32;
    let mut free_clusters = 0u32;
    let mut total_clusters = 0u32;
    // SAFETY: `root_wide` is NUL-terminated and every out-pointer is valid.
    let queried = unsafe {
        GetDiskFreeSpaceW(
            wide_ptr(&root_wide),
            Some(&mut sectors_per_cluster),
            Some(&mut bytes_per_sector),
            Some(&mut free_clusters),
            Some(&mut total_clusters),
        )
    }
    .is_ok();
    if !queried || !is_valid_sector_size(bytes_per_sector) {
        return 0;
    }
    bytes_per_sector
}

/// `PROGRESS_CONTINUE` from `winbase.h` (the binding module needs a feature that is not enabled).
const PROGRESS_CONTINUE: u32 = 0;
/// `PROGRESS_CANCEL` from `winbase.h`.
const PROGRESS_CANCEL: u32 = 1;

/// DESIGN.md §7.6: post progress at most every 50 ms (~20 Hz).
const PROGRESS_THROTTLE_NS: i64 = 50 * 1_000_000;

/// Process-wide staging-name counter (unique per process, per copy).
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Callback state shared with the worker threads.
#[derive(Default)]
struct Callbacks {
    progress: Option<ProgressCallback>,
    item_status: Option<ItemStatusCallback>,
    conflict: Option<ConflictCallback>,
    history: Option<HistoryConsent>,
}

struct SpeedSample {
    time: Instant,
    bytes: u64,
    files: u64,
}

/// Adaptive dual-track EMA state (tau ~= 1.2 s) for Bytes/s and Files/s.
#[derive(Debug, Default)]
struct EmaSpeedState {
    ema_bps: f64,
    ema_fps: f64,
    last_update: Option<Instant>,
    last_observed_files: u64,
}

const EMA_TAU_SECS: f64 = 1.2;
const ERROR_USER_MAPPED_FILE_CODE: u32 = 1224;
static RENAME_ASIDE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Replaces an in-use destination (e.g. a running .exe/.dll returning ERROR_ACCESS_DENIED,
/// ERROR_SHARING_VIOLATION, or ERROR_USER_MAPPED_FILE) by renaming the locked destination to
/// a sibling *.old.<pid>.<seq>, moving the completed staging file into place, and scheduling
/// the old file for reboot deletion (MOVEFILE_DELAY_UNTIL_REBOOT, best-effort when elevated).
fn try_rename_aside_replace(staging_extended: &str, destination_extended: &str) -> Result<(), u32> {
    let pid = unsafe { GetCurrentProcessId() };
    let seq = RENAME_ASIDE_SEQ.fetch_add(1, Ordering::Relaxed);
    let old_extended = format!("{destination_extended}.old.{pid}.{seq}");
    let dest_wide = to_wide(destination_extended);
    let old_wide = to_wide(&old_extended);
    let staging_wide = to_wide(staging_extended);

    if unsafe { MoveFileExW(wide_ptr(&dest_wide), wide_ptr(&old_wide), MOVE_FILE_FLAGS(0)) }
        .is_err()
    {
        return Err(last_error_code());
    }

    if unsafe {
        MoveFileExW(
            wide_ptr(&staging_wide),
            wide_ptr(&dest_wide),
            MOVEFILE_REPLACE_EXISTING,
        )
    }
    .is_err()
    {
        let err = last_error_code();
        let _ = unsafe { MoveFileExW(wide_ptr(&old_wide), wide_ptr(&dest_wide), MOVE_FILE_FLAGS(0)) };
        return Err(err);
    }

    let _ = unsafe {
        MoveFileExW(
            wide_ptr(&old_wide),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
    Ok(())
}

#[derive(Debug, Clone)]
enum HardlinkState {
    InProgress,
    Ready(String),
    Failed,
}

/// RAII publisher for `Shared::hardlink_map`: guarantees waiters on `hardlink_cv` are always woken
/// even on early return, error, or cancel, and publishes `Ready(destination)` only after the
/// canonical copy succeeds.
struct HardlinkPublisher<'a> {
    shared: &'a Shared,
    key: (u32, u64),
    published: bool,
}

impl<'a> HardlinkPublisher<'a> {
    fn mark_ready(&mut self, destination: String) {
        let mut map = self
            .shared
            .hardlink_map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(self.key, HardlinkState::Ready(destination));
        self.published = true;
        drop(map);
        self.shared.hardlink_cv.notify_all();
    }
}

impl Drop for HardlinkPublisher<'_> {
    fn drop(&mut self) {
        if !self.published {
            let mut map = self
                .shared
                .hardlink_map
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(map.get(&self.key), Some(HardlinkState::InProgress)) {
                map.insert(self.key, HardlinkState::Failed);
            }
            drop(map);
            self.shared.hardlink_cv.notify_all();
        }
    }
}

#[derive(Debug, Clone, Default)]
struct VolumeFacts {
    disk_number: Option<u32>,
    is_network: bool,
    is_removable: bool,
    is_rotational: Option<bool>,
    supports_block_cloning: bool,
    is_wsl: bool,
    is_cdrom: bool,
    no_acl: bool,
    no_ads: bool,
}

const AUTO_SSD_PER_QUEUE_LIMIT: usize = 4;
const MAX_SSD_PER_QUEUE_LIMIT: usize = 8;
const AUTO_SSD_SMALL_FILE_LIMIT: usize = 16;
const MAX_SSD_SMALL_FILE_LIMIT: usize = 24;
const REMOVABLE_MIXED_PER_QUEUE_LIMIT: usize = 2;
const NETWORK_PER_QUEUE_LIMIT: usize = 4;
const NETWORK_SMALL_FILE_LIMIT: usize = 24;
const REMOTE_SMALL_FILE_LIMIT: usize = 16;
const WSL_9P_PER_QUEUE_LIMIT: usize = 2;
const SMALL_FILE_TURBO_MIN_ITEMS: usize = 16;

/// Returns `true` when `items` is a small-file batch (>= 16 files and >= 70% are <= `threshold`,
/// at least 256 KiB) that benefits from higher SSD/NVMe, SMB3, and pooled remote concurrency.
pub(crate) fn is_small_file_batch(items: &[JobItem], threshold: u64) -> bool {
    let cap = threshold.max(256 * 1024);
    let mut file_count = 0usize;
    let mut small_count = 0usize;
    for item in items {
        if item.is_directory {
            continue;
        }
        file_count += 1;
        if item.size <= cap {
            small_count += 1;
        }
    }
    file_count >= SMALL_FILE_TURBO_MIN_ITEMS && small_count * 10 >= file_count * 7
}

/// Cancel-aware bounded concurrency gate for one destination physical disk, drive, or remote
/// endpoint.
struct QueueGate {
    in_flight: Mutex<usize>,
    cv: Condvar,
}

struct QueueGateGuard {
    gate: Arc<QueueGate>,
}

impl QueueGate {
    fn new() -> Self {
        Self {
            in_flight: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    /// Acquires one concurrency slot up to `limit.max(1)`, returning `None` if cancelled.
    fn acquire(self: &Arc<Self>, limit: usize, cancel: &AtomicBool) -> Option<QueueGateGuard> {
        let cap = limit.max(1);
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *in_flight >= cap {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(in_flight, Duration::from_millis(50))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            in_flight = guard;
        }
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        *in_flight += 1;
        Some(QueueGateGuard {
            gate: Arc::clone(self),
        })
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }
}

impl Drop for QueueGateGuard {
    fn drop(&mut self) {
        let mut in_flight = self
            .gate
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *in_flight = in_flight.saturating_sub(1);
        self.gate.cv.notify_all();
    }
}

fn same_physical_from_facts(
    src_facts: &VolumeFacts,
    dst_facts: &VolumeFacts,
    src_path: &str,
    dst_path: &str,
    options: &CopyOptions,
) -> bool {
    if let (Some(s), Some(d)) = (
        crate::platform::topology::extract_drive_letter(src_path),
        crate::platform::topology::extract_drive_letter(dst_path),
    ) {
        if s == d {
            return true;
        }
        if crate::platform::topology::parse_groups(&options.drive_groups)
            .iter()
            .any(|group| group.contains(&s) && group.contains(&d))
        {
            return true;
        }
        return src_facts.disk_number.is_some() && src_facts.disk_number == dst_facts.disk_number;
    }
    if let (Some((s_server, s_share)), Some((d_server, d_share))) = (
        crate::platform::topology::unc_parts(src_path),
        crate::platform::topology::unc_parts(dst_path),
    ) {
        return match options.unc_policy {
            1 => s_server == d_server,
            2 => true,
            _ => s_server == d_server && s_share == d_share,
        };
    }
    false
}

/// Computes the bounded per-queue concurrency limit for a `(source, destination)` pair from cached
/// volume facts and `CopyOptions`.
#[cfg(test)]
fn resolve_queue_limit(
    src_facts: &VolumeFacts,
    dst_facts: &VolumeFacts,
    src_path: &str,
    dst_path: &str,
    options: &CopyOptions,
) -> usize {
    resolve_queue_limit_ex(src_facts, dst_facts, src_path, dst_path, options, false)
}

fn resolve_queue_limit_ex(
    src_facts: &VolumeFacts,
    dst_facts: &VolumeFacts,
    src_path: &str,
    dst_path: &str,
    options: &CopyOptions,
    small_file_turbo: bool,
) -> usize {
    let effective = options.effective_workers();
    let parallel = crate::platform::topology::parse_letters(&options.parallel_drives);
    let forced_parallel = [src_path, dst_path]
        .iter()
        .filter_map(|p| crate::platform::topology::extract_drive_letter(p))
        .any(|letter| parallel.contains(&letter));

    let same_physical = same_physical_from_facts(src_facts, dst_facts, src_path, dst_path, options);
    let serialize = if forced_parallel {
        false
    } else {
        match options.hdd_mode {
            crate::platform::topology::HddMode::DiffHdd => false,
            crate::platform::topology::HddMode::SameHdd => true,
            crate::platform::topology::HddMode::Auto => {
                if same_physical {
                    if crate::platform::topology::extract_drive_letter(src_path).is_some() {
                        src_facts.is_rotational != Some(false)
                    } else {
                        true
                    }
                } else {
                    let dst_is_network_or_remote = dst_facts.is_network || is_remote_url(dst_path);
                    src_facts.is_rotational == Some(true)
                        || dst_facts.is_rotational == Some(true)
                        || (!dst_is_network_or_remote && dst_facts.is_rotational.is_none())
                }
            }
        }
    };
    if serialize {
        return 1;
    }

    let is_remote = is_remote_url(src_path) || is_remote_url(dst_path);
    let is_smb = src_facts.is_network || dst_facts.is_network;
    let cpu_turbo_cap = std::thread::available_parallelism()
        .map(|n| (n.get() * 2).clamp(8, MAX_SSD_SMALL_FILE_LIMIT))
        .unwrap_or(AUTO_SSD_SMALL_FILE_LIMIT);

    let mut limit = if small_file_turbo && options.workers <= 0 {
        if is_smb && !is_remote {
            NETWORK_SMALL_FILE_LIMIT
        } else if is_remote {
            REMOTE_SMALL_FILE_LIMIT
        } else {
            AUTO_SSD_SMALL_FILE_LIMIT.max(cpu_turbo_cap)
        }
    } else if options.workers <= 0 {
        effective.min(AUTO_SSD_PER_QUEUE_LIMIT)
    } else if options.disk_aware_queue {
        let cap = if small_file_turbo {
            MAX_SSD_SMALL_FILE_LIMIT
        } else {
            MAX_SSD_PER_QUEUE_LIMIT
        };
        effective.min(cap)
    } else {
        effective
    };

    if options.enhanced_media && src_facts.is_cdrom { return 1; }
    if !forced_parallel {
        if src_facts.is_removable && dst_facts.is_removable {
            return 1;
        }
        if src_facts.is_removable || dst_facts.is_removable {
            limit = limit.min(REMOVABLE_MIXED_PER_QUEUE_LIMIT);
        }
        if src_facts.is_wsl || dst_facts.is_wsl {
            limit = limit.min(WSL_9P_PER_QUEUE_LIMIT);
        } else if is_remote {
            let remote_cap = if small_file_turbo {
                REMOTE_SMALL_FILE_LIMIT
            } else {
                NETWORK_PER_QUEUE_LIMIT
            };
            limit = limit.min(remote_cap);
        } else if is_smb {
            let smb_cap = if small_file_turbo {
                NETWORK_SMALL_FILE_LIMIT
            } else {
                NETWORK_PER_QUEUE_LIMIT
            };
            limit = limit.min(smb_cap);
        }
        if options.hdd_mode == crate::platform::topology::HddMode::Auto
            && dst_facts.is_rotational == Some(true)
        {
            limit = 1;
        }
    }

    limit.max(1)
}

/// Classified storage media class for batch scheduling (LPT on SSD vs sequential on HDD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMediaKind {
    Ssd,
    Hdd,
    Optical,
    Removable,
    Network,
}

fn classify_batch_media(src: &VolumeFacts, dst: &VolumeFacts) -> BatchMediaKind {
    if src.is_network || dst.is_network {
        BatchMediaKind::Network
    } else if src.is_removable || dst.is_removable {
        BatchMediaKind::Removable
    } else if src.is_rotational == Some(true) || dst.is_rotational == Some(true) {
        BatchMediaKind::Hdd
    } else {
        BatchMediaKind::Ssd
    }
}

/// Schedules a mixed batch of directories, large files, and small files according to target media:
///
/// - Directories are always kept ahead of files so parent directories are created first.
/// - On `Hdd` / `Removable`, file order preserves the original directory-walk locality to avoid
///   disk-head thrashing.
/// - On `Ssd` / `Network`, large files (`> small_threshold_bytes`) are placed first in
///   Longest-Processing-Time-First (LPT, largest-first) order so multi-worker pools never stall on
///   a single straggler file at the end, while small files stay grouped in directory order to fill
///   worker gaps.
pub fn schedule_mixed_batch_for_media(
    items: &mut [JobItem],
    media: BatchMediaKind,
    small_threshold_bytes: u64,
) {
    if items.len() <= 1 {
        return;
    }
    match media {
        BatchMediaKind::Optical | BatchMediaKind::Hdd | BatchMediaKind::Removable => {
            items.sort_by_key(|item| if item.is_directory { 0u8 } else { 1u8 });
        }
        BatchMediaKind::Ssd | BatchMediaKind::Network => {
            items.sort_by(|a, b| {
                let rank = |it: &JobItem| -> u8 {
                    if it.is_directory {
                        0
                    } else if it.size > small_threshold_bytes {
                        1
                    } else {
                        2
                    }
                };
                let ra = rank(a);
                let rb = rank(b);
                if ra != rb {
                    return ra.cmp(&rb);
                }
                if ra == 1 {
                    b.size.cmp(&a.size)
                } else {
                    std::cmp::Ordering::Equal
                }
            });
        }
    }
}

/// Minimum file size (256 MiB) for single-file multi-worker parallel NVMe range copy.
const HUGE_FILE_PARALLEL_THRESHOLD_BYTES: u64 = 256 * 1024 * 1024;
/// Range alignment (4 MiB) for parallel huge-file copy stripes.
const HUGE_FILE_RANGE_ALIGN_BYTES: u64 = 4 * 1024 * 1024;

/// Partitions `total_size` into up to `max_workers` contiguous `(offset, len)` ranges where every
/// split boundary is aligned to `align_bytes`, covering `[0, total_size)` with no gaps or overlap.
pub fn partition_huge_file_ranges(
    total_size: u64,
    max_workers: usize,
    align_bytes: u64,
) -> Vec<(u64, u64)> {
    if total_size == 0 {
        return Vec::new();
    }
    let align = align_bytes.max(4096);
    let workers = max_workers.clamp(1, 4) as u64;
    if workers <= 1 || total_size <= align * 2 {
        return vec![(0, total_size)];
    }
    let raw_step = total_size.div_ceil(workers);
    let aligned_step = raw_step.div_ceil(align).saturating_mul(align).max(align);
    let mut ranges = Vec::with_capacity(workers as usize);
    let mut offset = 0u64;
    while offset < total_size {
        let remaining = total_size - offset;
        let len = if ranges.len() + 1 >= workers as usize || remaining <= aligned_step {
            remaining
        } else {
            aligned_step
        };
        ranges.push((offset, len));
        offset += len;
    }
    ranges
}

/// Computes the bounded worker-pool size from per-queue budgets and item count so Auto mode never
/// spawns idle threads or allocates unused chunk buffers.
fn compute_bounded_worker_count_with<F>(
    items: &[JobItem],
    options: &CopyOptions,
    mut probe: F,
) -> usize
where
    F: FnMut(&str) -> (String, VolumeFacts),
{
    if items.is_empty() {
        return 0;
    }
    let effective = options.effective_workers();
    let small_file_turbo = is_small_file_batch(items, options.small_file_bytes as u64);
    let max_ceiling = if small_file_turbo && options.workers <= 0 {
        effective.max(NETWORK_SMALL_FILE_LIMIT)
    } else {
        effective
    };
    let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
    let mut per_dst_key_limit: HashMap<String, usize> = HashMap::new();

    for item in items {
        let src_root = VolumeProbeCache::root_for(&item.source);
        let (dst_key, dst_facts) = probe(&item.destination);
        if !seen_pairs.insert((src_root, dst_key.clone())) {
            continue;
        }
        let (_, src_facts) = probe(&item.source);
        let limit = resolve_queue_limit_ex(
            &src_facts,
            &dst_facts,
            &item.source,
            &item.destination,
            options,
            small_file_turbo,
        );
        per_dst_key_limit
            .entry(dst_key)
            .and_modify(|existing| *existing = (*existing).max(limit))
            .or_insert(limit);
    }

    let total_gate_budget: usize = per_dst_key_limit.values().copied().sum();
    let bounded = if options.workers <= 0 || options.disk_aware_queue {
        max_ceiling.min(total_gate_budget.max(1))
    } else if total_gate_budget == 1 && per_dst_key_limit.len() == 1 {
        1
    } else {
        max_ceiling
    };

    bounded.min(items.len()).clamp(1, max_ceiling)
}

/// Run-scoped cache for repeated volume probes. Entries are keyed by normalized volume root and
/// are cleared at every `start()` so hot-plugged devices and remounted shares are re-queried.
struct VolumeProbeCache {
    facts: RwLock<HashMap<String, VolumeFacts>>,
}

impl VolumeProbeCache {
    fn new() -> Self {
        Self {
            facts: RwLock::new(HashMap::new()),
        }
    }

    fn clear(&self) {
        self.facts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn root_for(path: &str) -> String {
        if is_remote_url(path) {
            let lower = path.trim().to_ascii_lowercase();
            if let Some(pos) = lower.find("://") {
                if let Some(host) = lower[pos + 3..].split(['/', '\\']).next() {
                    if !host.is_empty() {
                        return format!("remote:{}:{}", &lower[..pos], host);
                    }
                }
            }
            return format!("remote:{}", lower);
        }

        let clean = strip_extended_prefix(path.trim());
        if let Some(drive) = crate::platform::topology::extract_drive_letter(&clean) {
            return format!("{}:\\", drive.to_ascii_uppercase());
        }

        let unc_rest = clean
            .strip_prefix(r"\\")
            .or_else(|| clean.strip_prefix(r"//"));
        if let Some(rest) = unc_rest {
            let mut parts = rest.split(['\\', '/']).filter(|part| !part.is_empty());
            if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
                return format!(
                    "\\\\{}\\{}",
                    server.to_ascii_lowercase(),
                    share.to_ascii_lowercase()
                );
            }
        }

        "local:default".to_owned()
    }

    fn facts_for(&self, path: &str) -> VolumeFacts {
        let root = Self::root_for(path);
        if let Some(facts) = self
            .facts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .cloned()
        {
            return facts;
        }

        let mut guard = self
            .facts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(facts) = guard.get(&root).cloned() {
            return facts;
        }

        let clean = strip_extended_prefix(path.trim());
        let is_wsl = crate::platform::topology::is_wsl_path(&clean);
        let drive = crate::platform::topology::extract_drive_letter(&clean);
        let facts = if is_remote_url(path) {
            VolumeFacts {
                is_network: true,
                ..VolumeFacts::default()
            }
        } else if is_wsl {
            VolumeFacts {
                is_network: true,
                is_wsl: true,
                no_acl: true,
                no_ads: true,
                ..VolumeFacts::default()
            }
        } else if let Some(drive) = drive {
            let disk_number = crate::platform::topology::get_drive_device_number(drive);
            let is_network = crate::core::fs_extra::is_network_drive_or_unc(path);
            let is_removable = crate::core::fs_extra::is_removable_drive(path);
            let caps = crate::platform::topology::volume_capabilities(drive);
            let is_cdrom = crate::platform::topology::is_cdrom_drive(path)
                || caps.as_ref().is_some_and(|c| c.optical && c.read_only);
            let is_rotational = if !is_network && disk_number.is_some() {
                crate::platform::topology::is_rotational(drive)
            } else {
                None
            };
            VolumeFacts {
                disk_number,
                is_network,
                is_removable,
                is_rotational,
                supports_block_cloning:
                    crate::platform::block_clone::volume_supports_block_cloning(path),
                is_wsl: false,
                no_acl: caps.as_ref().is_some_and(|c| !c.supports_acl),
                no_ads: caps.as_ref().is_some_and(|c| !c.supports_ads),
                is_cdrom,
            }
        } else {
            VolumeFacts {
                is_network: clean.starts_with(r"\\") || clean.starts_with(r"//"),
                ..VolumeFacts::default()
            }
        };
        guard.insert(root, facts.clone());
        facts
    }

    fn disk_queue_key(&self, destination: &str) -> String {
        match RemoteEndpoint::parse(destination) {
            RemoteEndpoint::Ftp { host, port, .. } => {
                format!("ftp:{}:{}", host.to_ascii_lowercase(), port)
            }
            RemoteEndpoint::WebDav { host, port, .. } => {
                format!("webdav:{}:{}", host.to_ascii_lowercase(), port)
            }
            RemoteEndpoint::Sftp { host, port, .. } => {
                format!("sftp:{}:{}", host.to_ascii_lowercase(), port)
            }
            RemoteEndpoint::Nfs3 {
                host, port, export, ..
            } => {
                format!(
                    "nfs3:{}:{}:{}",
                    host.to_ascii_lowercase(),
                    port,
                    export.to_ascii_lowercase()
                )
            }
            RemoteEndpoint::Local(_) | RemoteEndpoint::Nfs(_) => {
                let facts = self.facts_for(destination);
                if let Some(disk_num) = facts.disk_number {
                    return format!("disk:{disk_num}");
                }
                if let Some(drive) = crate::platform::topology::extract_drive_letter(destination) {
                    return format!("drive:{}", drive.to_ascii_uppercase());
                }
                let root = Self::root_for(destination);
                if root.starts_with(r"\\") {
                    return format!("unc:{root}");
                }
                "local:default".to_owned()
            }
        }
    }

    fn supports_block_cloning(&self, path: &str) -> bool {
        self.facts_for(path).supports_block_cloning
    }

    fn is_network(&self, path: &str) -> bool {
        self.facts_for(path).is_network
    }

    /// Zero-allocation fast check whether `path` maps to the cached volume root `cached_root`.
    fn root_matches(cached_root: &str, path: &str) -> bool {
        let root_bytes = cached_root.as_bytes();
        if root_bytes.len() == 3
            && root_bytes[0].is_ascii_uppercase()
            && root_bytes[1] == b':'
            && root_bytes[2] == b'\\'
        {
            let trimmed = path.trim();
            let clean = trimmed.strip_prefix("\\\\?\\").unwrap_or(trimmed);
            let bytes = clean.as_bytes();
            if bytes.len() >= 2
                && bytes[0].to_ascii_uppercase() == root_bytes[0]
                && bytes[1] == b':'
            {
                return true;
            }
        }
        Self::root_for(path) == cached_root
    }
}

const SPEED_SAMPLE_COALESCE_NS: i64 = 25_000_000;

/// Zero-allocation slice returning the parent directory of `path`, preserving drive roots (`X:\`,
/// `\\?\X:\`) and stopping cleanly at UNC share roots (`\\server\share`, `\\?\UNC\server\share`).
fn parent_dir_slice(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let stripped = trimmed
        .strip_prefix("\\\\?\\UNC\\")
        .or_else(|| trimmed.strip_prefix("\\\\?\\"))
        .unwrap_or(trimmed);
    if stripped.len() == 2 && stripped.as_bytes()[0].is_ascii_alphabetic() && stripped.as_bytes()[1] == b':' {
        return "";
    }
    if trimmed.starts_with("\\\\?\\UNC\\") {
        let segs = trimmed["\\\\?\\UNC\\".len()..]
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .count();
        if segs <= 2 {
            return "";
        }
    } else if let Some(rest) = trimmed.strip_prefix("\\\\") {
        if !trimmed.starts_with("\\\\?\\") {
            let segs = rest.split(['\\', '/']).filter(|s| !s.is_empty()).count();
            if segs <= 2 {
                return "";
            }
        }
    }
    match trimmed.rfind(['\\', '/']) {
        Some(pos) if pos > 0 => {
            if pos == 2 && trimmed.as_bytes()[1] == b':' {
                &trimmed[..=pos]
            } else if pos == 6
                && trimmed.starts_with("\\\\?\\")
                && trimmed.as_bytes().get(5) == Some(&b':')
            {
                &trimmed[..=pos]
            } else {
                &trimmed[..pos]
            }
        }
        _ => "",
    }
}

/// Run-scoped concurrent cache of destination parent directories confirmed to exist.
///
/// Uses `RwLock<HashSet<String>>` so concurrent workers share read-only hits without serializing
/// on an exclusive mutex, and is cleared at every `CopyEngine::start()`.
struct ParentDirCache {
    dirs: RwLock<HashSet<String>>,
}

impl ParentDirCache {
    fn new() -> Self {
        Self {
            dirs: RwLock::new(HashSet::new()),
        }
    }

    fn clear(&self) {
        self.dirs
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn ensure_exists(&self, dir_path: &str) -> bool {
        let key = canonical_path_key(dir_path);
        if key.is_empty() {
            return true;
        }
        {
            let known = self
                .dirs
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if known.contains(&key) {
                return true;
            }
        }
        if ensure_directory_exists(dir_path) {
            self.dirs
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key);
            true
        } else {
            false
        }
    }
}

/// Per-worker thread-local scratch cache (fresh per `CopyEngine::start()`) avoiding repeated
/// lock acquisitions and allocations when consecutive items share the same parent folder or
/// `(source_volume, destination_volume)` pair.
struct WorkerScratch<'a> {
    last_parent: String,
    last_gate_roots: Option<(String, String)>,
    last_gate: Option<(Arc<QueueGate>, usize)>,
    remote_sessions: crate::core::remote::session_pool::WorkerRemoteSessions<'a>,
}

impl<'a> WorkerScratch<'a> {
    fn new(ftp_client: Option<&'a FtpClient>) -> Self {
        Self {
            last_parent: String::new(),
            last_gate_roots: None,
            last_gate: None,
            remote_sessions: crate::core::remote::session_pool::WorkerRemoteSessions::new(ftp_client),
        }
    }
}

enum DirectSmallFileOutcome {
    Finished,
    DestinationAlreadyExists,
}

/// All state a worker thread needs. The owner (`CopyEngine`) keeps the joiner handles separate.
struct Shared {
    queue: JobQueue,
    state_machine: StateMachineHarness,
    pause_event: ScopedHandle,
    start_gate_event: ScopedHandle,
    start_gate_open: AtomicBool,
    cancel_requested: AtomicBool,
    /// Monotonic run counter so a detached cancel-sweep thread from a prior run can never cancel
    /// workers belonging to a subsequent run on the same `CopyEngine`.
    run_generation: AtomicU64,
    /// `CopyOptions::non_stop` for this run (continue vs stop-on-error).
    non_stop_mode: AtomicBool,
    /// Set when a failed item stopped scheduling in non-NonStop mode.
    stop_on_error: AtomicBool,
    is_paused: AtomicBool,
    is_running: AtomicBool,
    completion_committed: AtomicBool,
    cancel_sweep_active: AtomicBool,
    active_workers: AtomicI32,
    completion_pending: AtomicI32,
    total_files: AtomicU64,
    completed_files: AtomicU64,
    failed_files: AtomicU64,
    skipped_files: AtomicU64,
    skipped_bytes: AtomicU64,
    worker_count_total: std::sync::atomic::AtomicUsize,
    small_file_turbo: AtomicBool,
    total_bytes: AtomicU64,
    completed_bytes: AtomicU64,
    options: Mutex<CopyOptions>,
    worker_handles: Mutex<Vec<ScopedHandle>>,
    completion_mutex: Mutex<()>,
    completion_cv: Condvar,
    directory_moves: Mutex<Vec<JobItem>>,
    sync_items: Mutex<Vec<JobItem>>,
    leaf_directory_ids: Mutex<HashSet<u64>>,
    parent_dir_cache: ParentDirCache,
    speed_samples: Mutex<VecDeque<SpeedSample>>,
    ema_state: Mutex<EmaSpeedState>,
    pending_speed_bytes: AtomicU64,
    last_speed_flush_ns: AtomicI64,
    callbacks: Mutex<Callbacks>,
    has_item_status_callback: AtomicBool,
    reporting_progress: AtomicBool,
    last_progress_report_ns: AtomicI64,
    clock_origin: Instant,
    hardlink_map: Mutex<std::collections::HashMap<(u32, u64), HardlinkState>>,
    hardlink_cv: Condvar,
    /// Source hashes accumulated while copying for the non-perfect verify mode.
    streamed_hashes: Mutex<HashMap<u64, Vec<u8>>>,
    /// Verified digests cached by `verify_copied_file` so `add_verify_info` never hashes twice.
    last_verified_hashes: Mutex<HashMap<u64, Vec<u8>>>,
    /// Item IDs whose destination already existed before writing, so `UndoLog` never records
    /// `CreatedFile`/`CreatedDir` (which would delete pre-existing user files on Undo).
    overwritten_item_ids: Mutex<HashSet<u64>>,
    /// Worker-side pre-flight gate for `sync_delete_first` / `estimate_mode` so `CopyEngine::start`
    /// never blocks the caller/UI thread on slow SMB enumeration or deletion.
    preflight_pending: AtomicBool,
    preflight_claimed: AtomicBool,
    preflight_done_mutex: Mutex<bool>,
    preflight_done_cv: Condvar,
    estimate_roots: Mutex<Vec<String>>,
    /// Per-run file log writer (UI-free; see `core::transfer_log`).
    transfer_log: Mutex<Option<crate::core::transfer_log::TransferLog>>,
    has_transfer_log: AtomicBool,
    /// Optional crash-safe resume journal (Feature #1).
    resume_journal: Mutex<Option<crate::core::journal::ResumeJournal>>,
    has_resume_journal: AtomicBool,
    /// Optional undo/rollback transaction log (Feature #5).
    undo_log: Mutex<Option<crate::core::undo::UndoLog>>,
    undo_recording_enabled: AtomicBool,
    /// Dynamic shared token-bucket rate limiter (`0` = unlimited).
    rate_limiter: Arc<crate::core::rate_limiter::TokenBucketRateLimiter>,
    /// Per-drive/mount bounded concurrency gates when `disk_aware_queue` is enabled.
    drive_queue_locks: RwLock<HashMap<String, Arc<QueueGate>>>,
    /// Run-scoped volume topology and filesystem capability cache.
    volume_probe_cache: VolumeProbeCache,
    /// Job-scoped Volume Shadow Copy cache (at most 1 snapshot per volume per run + negative cache).
    vss_manager: crate::platform::vss::VssSnapshotManager,
    #[cfg(test)]
    test_pause_on_next_progress: AtomicBool,
    #[cfg(test)]
    test_cancel_on_next_progress: AtomicBool,
}

/// Computes the physical drive/mount serialization key for disk-aware queueing.
#[cfg(test)]
pub(crate) fn disk_queue_key(destination: &str) -> String {
    match RemoteEndpoint::parse(destination) {
        RemoteEndpoint::Ftp { host, port, .. } => {
            format!("ftp:{}:{}", host.to_ascii_lowercase(), port)
        }
        RemoteEndpoint::WebDav { host, port, .. } => {
            format!("webdav:{}:{}", host.to_ascii_lowercase(), port)
        }
        RemoteEndpoint::Sftp { host, port, .. } => {
            format!("sftp:{}:{}", host.to_ascii_lowercase(), port)
        }
        RemoteEndpoint::Nfs3 {
            host, port, export, ..
        } => {
            format!(
                "nfs3:{}:{}:{}",
                host.to_ascii_lowercase(),
                port,
                export.to_ascii_lowercase()
            )
        }
        RemoteEndpoint::Local(_) | RemoteEndpoint::Nfs(_) => {
            if let Some(drive) = crate::platform::topology::extract_drive_letter(destination) {
                if let Some(disk_num) = crate::platform::topology::get_drive_device_number(drive) {
                    return format!("disk:{disk_num}");
                }
                return format!("drive:{}", drive.to_ascii_uppercase());
            }
            let trimmed = destination.trim();
            let unc_rest = trimmed
                .strip_prefix(r"\\?\UNC\")
                .or_else(|| trimmed.strip_prefix(r"\\?\unc\"))
                .or_else(|| {
                    if !trimmed.starts_with(r"\\?\") {
                        trimmed.strip_prefix(r"\\")
                    } else {
                        None
                    }
                });
            if let Some(rest) = unc_rest {
                let mut parts = rest.split(['\\', '/']).filter(|s| !s.is_empty());
                if let Some(server) = parts.next() {
                    if let Some(share) = parts.next() {
                        return format!(
                            "unc:{}:{}",
                            server.to_ascii_lowercase(),
                            share.to_ascii_lowercase()
                        );
                    }
                    return format!("unc:{}", server.to_ascii_lowercase());
                }
            }
            "local:default".to_owned()
        }
    }
}

/// Returns true when destination exists with identical byte size and equal/newer mtime.
fn should_skip_older_or_diff(source: &str, destination: &str) -> bool {
    if is_remote_url(source) || is_remote_url(destination) {
        return false;
    }
    let (Ok(src_meta), Ok(dst_meta)) = (
        std::fs::metadata(to_extended_path(source)),
        std::fs::metadata(to_extended_path(destination)),
    ) else {
        return false;
    };
    if src_meta.len() != dst_meta.len() {
        return false;
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(src_mtime), Ok(dst_mtime)) => src_mtime <= dst_mtime,
        _ => false,
    }
}

#[cfg(test)]
mod phase3_engine_tests {
    use super::*;
    use crate::core::hash::HashAlgo;
    use crate::core::types::{ConflictPolicy, ItemState, JobItem, JobKind, TransferMode};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::{Arc, Mutex as StdMutex};

    #[test]
    fn disk_queue_key_groups_same_drive_unc_and_remote_endpoints() {
        assert_eq!(
            disk_queue_key(r"C:\alpha\one.bin"),
            disk_queue_key(r"c:/beta/two.bin")
        );
        assert_ne!(
            disk_queue_key(r"\\nas01\Media\a.mkv"),
            disk_queue_key(r"\\nas01\Backups\b.mkv")
        );
        assert_eq!(
            disk_queue_key(r"\\?\UNC\NAS01\Media\a.mkv"),
            disk_queue_key(r"\\nas01\media\other.mkv")
        );
        assert_eq!(
            disk_queue_key("ftp://user:pass@files.example.com:21/dir/a.bin"),
            disk_queue_key("ftp://other@FILES.EXAMPLE.COM:21/other/b.bin")
        );
        assert_ne!(
            disk_queue_key("ftp://files.example.com:21/a.bin"),
            disk_queue_key("sftp://files.example.com:22/a.bin")
        );
    }

    #[test]
    fn volume_probe_cache_normalizes_local_and_unc_roots() {
        assert_eq!(
            VolumeProbeCache::root_for(r"c:\alpha\one.bin"),
            VolumeProbeCache::root_for(r"C:\beta\two.bin")
        );
        assert_eq!(
            VolumeProbeCache::root_for(r"\\?\UNC\NAS01\Media\a.bin"),
            VolumeProbeCache::root_for(r"\\NAS01\MEDIA\b.bin")
        );
        assert_eq!(
            VolumeProbeCache::root_for(r"\\NAS01\Media\a.bin"),
            r"\\nas01\media"
        );
    }

    #[test]
    fn bounded_concurrency_gate_caps_auto_ssd_hdd_removable_network_and_item_count() {
        let ssd_c = VolumeFacts {
            disk_number: Some(0),
            is_network: false,
            is_removable: false,
            is_rotational: Some(false),
            supports_block_cloning: true,
            ..VolumeFacts::default()
        };
        let ssd_d = VolumeFacts {
            disk_number: Some(1),
            ..ssd_c.clone()
        };
        let hdd_e = VolumeFacts {
            disk_number: Some(2),
            is_rotational: Some(true),
            supports_block_cloning: false,
            ..ssd_c.clone()
        };
        let usb_f = VolumeFacts {
            disk_number: Some(3),
            is_removable: true,
            is_rotational: Some(false),
            supports_block_cloning: false,
            is_network: false,
            ..VolumeFacts::default()
        };
        let usb_g = VolumeFacts {
            disk_number: Some(4),
            ..usb_f.clone()
        };
        let net_z = VolumeFacts {
            disk_number: None,
            is_network: true,
            is_removable: false,
            is_rotational: None,
            supports_block_cloning: false,
            ..VolumeFacts::default()
        };

        // 1. Auto SSD -> capped at 4 per queue (or host effective_workers on low-core CI runners)
        //    instead of 16..32 threads.
        let auto_opts = CopyOptions::default();
        let auto_eff = auto_opts.effective_workers();
        assert_eq!(
            resolve_queue_limit(&ssd_c, &ssd_c, r"C:\a.bin", r"C:\b.bin", &auto_opts),
            AUTO_SSD_PER_QUEUE_LIMIT.min(auto_eff)
        );

        // 2. Explicit NvmeTurbo (workers=16, DiffHdd, disk_aware_queue=true) -> bounded to 8 per drive.
        let mut turbo_opts = CopyOptions {
            workers: 16,
            hdd_mode: crate::platform::topology::HddMode::DiffHdd,
            disk_aware_queue: true,
            ..CopyOptions::default()
        };
        assert_eq!(
            resolve_queue_limit(&ssd_c, &ssd_c, r"C:\a.bin", r"C:\b.bin", &turbo_opts),
            MAX_SSD_PER_QUEUE_LIMIT
        );
        turbo_opts.disk_aware_queue = false;
        assert_eq!(
            resolve_queue_limit(&ssd_c, &ssd_c, r"C:\a.bin", r"C:\b.bin", &turbo_opts),
            16
        );

        // 3. Same HDD, SSD <-> HDD, or unknown local destination media serializes to 1
        //    unless parallel_drives forces parallel.
        let unknown_x = VolumeFacts {
            disk_number: Some(5),
            is_network: false,
            is_removable: false,
            is_rotational: None,
            supports_block_cloning: false,
            ..VolumeFacts::default()
        };
        assert_eq!(
            resolve_queue_limit(&ssd_c, &ssd_d, r"C:\a.bin", r"D:\b.bin", &auto_opts),
            AUTO_SSD_PER_QUEUE_LIMIT.min(auto_eff)
        );
        assert_eq!(
            resolve_queue_limit(&hdd_e, &hdd_e, r"E:\a.bin", r"E:\b.bin", &auto_opts),
            1
        );
        assert_eq!(
            resolve_queue_limit(&ssd_c, &hdd_e, r"C:\a.bin", r"E:\b.bin", &auto_opts),
            1
        );
        assert_eq!(
            resolve_queue_limit(&hdd_e, &ssd_c, r"E:\a.bin", r"C:\b.bin", &auto_opts),
            1
        );
        assert_eq!(
            resolve_queue_limit(&ssd_c, &unknown_x, r"C:\a.bin", r"X:\b.bin", &auto_opts),
            1
        );
        assert_eq!(
            resolve_queue_limit(&unknown_x, &unknown_x, r"X:\a.bin", r"X:\b.bin", &auto_opts),
            1
        );
        let forced_opts = CopyOptions {
            parallel_drives: "E".to_owned(),
            workers: 4,
            ..CopyOptions::default()
        };
        assert_eq!(
            resolve_queue_limit(&hdd_e, &hdd_e, r"E:\a.bin", r"E:\b.bin", &forced_opts),
            4
        );

        // 4. Removable USB/SD and Network/SMB bounds (both Auto and explicit high-worker caps).
        let explicit_high = CopyOptions {
            workers: 8,
            ..CopyOptions::default()
        };
        assert_eq!(
            resolve_queue_limit(&usb_f, &usb_g, r"F:\a.bin", r"G:\b.bin", &auto_opts),
            1
        );
        assert_eq!(
            resolve_queue_limit(&ssd_c, &usb_f, r"C:\a.bin", r"F:\b.bin", &auto_opts),
            REMOVABLE_MIXED_PER_QUEUE_LIMIT.min(auto_eff)
        );
        assert_eq!(
            resolve_queue_limit(&ssd_c, &usb_f, r"C:\a.bin", r"F:\b.bin", &explicit_high),
            REMOVABLE_MIXED_PER_QUEUE_LIMIT
        );
        assert_eq!(
            resolve_queue_limit(
                &ssd_c,
                &net_z,
                r"C:\a.bin",
                r"\\nas\share\b.bin",
                &auto_opts
            ),
            NETWORK_PER_QUEUE_LIMIT.min(auto_eff)
        );
        assert_eq!(
            resolve_queue_limit(
                &ssd_c,
                &net_z,
                r"C:\a.bin",
                r"\\nas\share\b.bin",
                &explicit_high
            ),
            NETWORK_PER_QUEUE_LIMIT
        );
        assert_eq!(
            resolve_queue_limit(
                &net_z,
                &net_z,
                r"\\nas\share\a.bin",
                r"\\nas\share\b.bin",
                &auto_opts
            ),
            1
        );

        // 5. Pool worker count caps by item count and sums across distinct SSD queues.
        let single_item = vec![JobItem {
            id: 1,
            source: r"C:\src\big.bin".to_owned(),
            destination: r"D:\dst\big.bin".to_owned(),
            ..JobItem::default()
        }];
        let two_drives_many: Vec<JobItem> = (0..10)
            .map(|i| JobItem {
                id: i + 1,
                source: r"C:\src\f.bin".to_owned(),
                destination: if i % 2 == 0 {
                    format!(r"C:\dst\f{i}.bin")
                } else {
                    format!(r"D:\dst\f{i}.bin")
                },
                ..JobItem::default()
            })
            .collect();
        let probe_fn = |path: &str| {
            let upper = path.to_ascii_uppercase();
            if upper.starts_with("D:") {
                ("disk:1".to_owned(), ssd_d.clone())
            } else if upper.starts_with("E:") {
                ("disk:2".to_owned(), hdd_e.clone())
            } else {
                ("disk:0".to_owned(), ssd_c.clone())
            }
        };

        assert_eq!(
            compute_bounded_worker_count_with(&single_item, &auto_opts, probe_fn),
            1
        );
        let multi_opts = CopyOptions {
            workers: 8,
            ..CopyOptions::default()
        };
        assert_eq!(
            compute_bounded_worker_count_with(&two_drives_many, &multi_opts, probe_fn),
            8
        );
        let single_drive_many: Vec<JobItem> = (0..10)
            .map(|i| JobItem {
                id: i + 1,
                source: r"C:\src\f.bin".to_owned(),
                destination: format!(r"C:\dst\f{i}.bin"),
                ..JobItem::default()
            })
            .collect();
        let auto_capped_opts = CopyOptions {
            workers: 0,
            ..CopyOptions::default()
        };
        assert_eq!(
            compute_bounded_worker_count_with(&single_drive_many, &auto_capped_opts, probe_fn),
            AUTO_SSD_PER_QUEUE_LIMIT.min(auto_capped_opts.effective_workers())
        );

        let hdd_many: Vec<JobItem> = (0..10)
            .map(|i| JobItem {
                id: i + 1,
                source: r"E:\src\f.bin".to_owned(),
                destination: format!(r"E:\dst\f{i}.bin"),
                ..JobItem::default()
            })
            .collect();
        assert_eq!(
            compute_bounded_worker_count_with(&hdd_many, &auto_capped_opts, probe_fn),
            1
        );
    }

    #[test]
    fn queue_gate_enforces_bound_and_wakes_on_cancel() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let gate = Arc::new(QueueGate::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let g = Arc::clone(&gate);
            let c = Arc::clone(&cancel);
            let cur = Arc::clone(&in_flight);
            let max_s = Arc::clone(&max_seen);
            handles.push(std::thread::spawn(move || {
                let _permit = g.acquire(2, &c).expect("permit acquired");
                let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                max_s.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(35));
                cur.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_seen.load(Ordering::SeqCst), 2);

        // Cancel wakes a waiter blocked on a saturated gate.
        let held = gate.acquire(1, &cancel).expect("hold single permit");
        let g2 = Arc::clone(&gate);
        let c2 = Arc::clone(&cancel);
        let waiter = std::thread::spawn(move || g2.acquire(1, &c2).is_none());
        std::thread::sleep(std::time::Duration::from_millis(15));
        cancel.store(true, Ordering::Release);
        gate.notify_all();
        assert!(waiter.join().unwrap(), "cancelled waiter must return None");
        drop(held);
    }

    #[test]
    fn copy_engine_bounded_concurrency_handles_single_item_cleanly() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!("sc_phase3_single_{}", std::process::id()));
        let src = base.join("one.bin");
        let dst = base.join("one_dst.bin");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&src, b"single-item-bounded-worker").unwrap();

        let item = JobItem {
            id: 1,
            kind: JobKind::Copy,
            source: src.to_string_lossy().into_owned(),
            destination: dst.to_string_lossy().into_owned(),
            size: 26,
            ..JobItem::default()
        };
        let options = CopyOptions {
            workers: 0,
            disk_aware_queue: true,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(&[item], &options));
        assert_eq!(
            engine.worker_ids.len(),
            1,
            "single-item transfer must spawn only 1 worker"
        );
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(
            std::fs::read(&dst).unwrap(),
            b"single-item-bounded-worker"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_engine_older_or_diff_and_blake3_verify_sets_verified_flag() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!(
                "sc_phase3_engine_{}_{}",
                std::process::id(),
                crate::core::hash::HashAlgo::Blake3.key()
            ));
        let src_dir = base.join("src");
        let dst_dir = base.join("dst");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&src_dir).expect("create src dir");
        std::fs::create_dir_all(&dst_dir).expect("create dst dir");

        let skip_src = src_dir.join("unchanged.txt");
        let skip_dst = dst_dir.join("unchanged.txt");
        std::fs::write(&skip_src, b"same-content").expect("write skip_src");
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&skip_dst, b"same-content").expect("write newer skip_dst");

        let ov_src = src_dir.join("updated.txt");
        let ov_dst = dst_dir.join("updated.txt");
        std::fs::write(&ov_dst, b"old").expect("write ov_dst");
        std::thread::sleep(std::time::Duration::from_millis(50));
        {
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&ov_src)
                .expect("open ov_src");
            f.write_all(b"new-blake3-verified-payload").expect("write ov_src");
            let _ = f.sync_all();
        }
        let ov_size = File::open(&ov_src).unwrap().metadata().unwrap().len();

        let statuses: Arc<StdMutex<Vec<(String, ItemState, bool)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let statuses_cb = Arc::clone(&statuses);

        let mut engine = CopyEngine::new();
        engine.set_item_status_callback(Some(Arc::new(move |item| {
            statuses_cb.lock().unwrap().push((
                item.source.clone(),
                item.state,
                item.verified,
            ));
        })));

        let items = vec![
            JobItem {
                id: 1,
                kind: JobKind::Copy,
                source: skip_src.to_string_lossy().into_owned(),
                destination: skip_dst.to_string_lossy().into_owned(),
                size: 12,
                ..JobItem::default()
            },
            JobItem {
                id: 2,
                kind: JobKind::Copy,
                source: ov_src.to_string_lossy().into_owned(),
                destination: ov_dst.to_string_lossy().into_owned(),
                size: ov_size,
                ..JobItem::default()
            },
        ];

        let mut options = CopyOptions::default();
        options.transfer_mode = TransferMode::CopyOverwrite;
        options.conflict = ConflictPolicy::OverwriteIfOlderOrDiff;
        options.verify = true;
        options.hash_algo = HashAlgo::Blake3;
        options.disk_aware_queue = true;
        options.workers = 2;

        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(
            std::fs::read(&ov_dst).expect("read ov_dst"),
            b"new-blake3-verified-payload"
        );
        let recorded = statuses.lock().unwrap();
        let skip_str = skip_src.to_string_lossy().into_owned();
        let ov_str = ov_src.to_string_lossy().into_owned();
        assert!(recorded
            .iter()
            .any(|(s, st, v)| s == &skip_str && *st == ItemState::Skipped && !v));
        assert!(recorded
            .iter()
            .any(|(s, st, v)| s == &ov_str && *st == ItemState::Done && *v));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parent_dir_cache_and_slice_helpers_cache_hits_and_reset_on_clear() {
        assert_eq!(parent_dir_slice(r"C:\Temp\Sub\file.bin"), r"C:\Temp\Sub");
        assert_eq!(parent_dir_slice(r"C:\file.bin"), r"C:\");
        assert_eq!(parent_dir_slice(r"\\nas\share\file.bin"), r"\\nas\share");
        assert_eq!(parent_dir_slice("file.bin"), "");

        assert!(VolumeProbeCache::root_matches(r"C:\", r"c:\dir\file.bin"));
        assert!(VolumeProbeCache::root_matches(
            r"C:\",
            r"\\?\C:\dir\file.bin"
        ));
        assert!(!VolumeProbeCache::root_matches(r"C:\", r"D:\dir\file.bin"));
        assert!(VolumeProbeCache::root_matches(
            r"\\nas\share",
            r"\\NAS\Share\sub\a.bin"
        ));

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!(
                "sc_stage4_parent_cache_{}_{}",
                std::process::id(),
                stamp
            ));
        let nested = base.join("a").join("b");
        let nested_str = nested.to_string_lossy().into_owned();
        let cache = ParentDirCache::new();
        assert!(cache.ensure_exists(&nested_str));
        assert!(nested.is_dir());
        assert!(cache.ensure_exists(&nested_str));
        assert_eq!(cache.dirs.read().unwrap().len(), 1);
        cache.clear();
        assert!(cache.dirs.read().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }
}

impl Shared {
    fn queue_gate(&self, destination: &str) -> Arc<QueueGate> {
        let key = self.volume_probe_cache.disk_queue_key(destination);
        {
            let locks = self
                .drive_queue_locks
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(gate) = locks.get(&key) {
                return Arc::clone(gate);
            }
        }
        let mut locks = self
            .drive_queue_locks
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(locks.entry(key).or_insert_with(|| Arc::new(QueueGate::new())))
    }

    fn acquire_queue_gate_cached(
        &self,
        source: &str,
        destination: &str,
        options: &CopyOptions,
        scratch: &mut WorkerScratch<'_>,
    ) -> Option<QueueGateGuard> {
        if let (Some((cached_src, cached_dst)), Some((gate, limit))) =
            (&scratch.last_gate_roots, &scratch.last_gate)
        {
            if VolumeProbeCache::root_matches(cached_src, source)
                && VolumeProbeCache::root_matches(cached_dst, destination)
            {
                if self.worker_count_total.load(Ordering::Relaxed) <= *limit {
                    return None;
                }
                return gate.acquire(*limit, &self.cancel_requested);
            }
        }
        let src_facts = self.volume_probe_cache.facts_for(source);
        let dst_facts = self.volume_probe_cache.facts_for(destination);
        let limit = resolve_queue_limit_ex(
            &src_facts,
            &dst_facts,
            source,
            destination,
            options,
            self.small_file_turbo.load(Ordering::Relaxed),
        );
        let gate = self.queue_gate(if options.enhanced_media && src_facts.is_cdrom { source } else { destination });
        scratch.last_gate_roots = Some((
            VolumeProbeCache::root_for(source),
            VolumeProbeCache::root_for(destination),
        ));
        scratch.last_gate = Some((Arc::clone(&gate), limit));
        gate.acquire(limit, &self.cancel_requested)
    }

    fn notify_queue_gates(&self) {
        let gates: Vec<Arc<QueueGate>> = self
            .drive_queue_locks
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        for gate in gates {
            gate.notify_all();
        }
    }

    fn finalize_remote_upload_verify(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        bytes: u64,
    ) -> bool {
        if let Err(error) = self.verify_remote_upload(item, options, bytes) {
            if self.cancel_requested.load(Ordering::SeqCst) {
                item.state = ItemState::Cancelled;
                item.error_message = "Transfer cancelled".to_string();
            } else {
                item.state = ItemState::Failed;
                item.error_message = error;
                self.failed_files.fetch_add(1, Ordering::SeqCst);
            }
            self.notify_item_status(item);
            return false;
        }
        if options.verify {
            item.verified = true;
        }
        true
    }

    fn lock_callbacks(&self) -> MutexGuard<'_, Callbacks> {
        self.callbacks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn options_snapshot(&self) -> CopyOptions {
        self.options
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn abort_in_flight_io(&self) {
        let handles = self
            .worker_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for handle in handles.iter() {
            // SAFETY: the handle is an open thread handle owned by the engine.
            let _ = unsafe { CancelSynchronousIo(handle.get()) };
        }
    }

    fn cancel(&self) {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
        let first_request = !self.cancel_requested.swap(true, Ordering::SeqCst);
        // Always sweep: I/O that started after an earlier sweep must be aborted too (P2-23).
        self.abort_in_flight_io();
        if !first_request {
            return;
        }
        self.is_paused.store(false, Ordering::SeqCst);
        if self.pause_event.is_valid() {
            let _ = unsafe { SetEvent(self.pause_event.get()) };
        }
        self.queue.shutdown();
        self.notify_queue_gates();
        self.preflight_done_cv.notify_all();
        // When workers are running, `commit_completion()` transitions to `EngineState::Cancelled`
        // once the workers finish aborting and draining the queue so the UI thread never blocks
        // inside `engine.wait()` while SMB handles are still closing.
        if !self.is_running.load(Ordering::SeqCst) {
            self.state_machine.transition_to(EngineState::Cancelled);
        }
    }

    /// Spawns a background cancel-sweep thread when a running engine is cancelled so in-flight
    /// synchronous I/O (`ReadFile`, `WriteFile`, `CreateFileW`, `DeleteFileW`, `RemoveDirectoryW`)
    /// is continuously aborted every 25 ms even while the UI message loop stays responsive.
    fn spawn_cancel_sweep(self: &Arc<Self>) {
        if !self.is_running.load(Ordering::SeqCst) {
            return;
        }
        if self.cancel_sweep_active.swap(true, Ordering::SeqCst) {
            return;
        }
        let my_gen = self.run_generation.load(Ordering::SeqCst);
        let shared = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("supercopy-cancel-sweep".to_owned())
            .spawn(move || {
                while shared.cancel_requested.load(Ordering::SeqCst)
                    && shared.run_generation.load(Ordering::SeqCst) == my_gen
                    && (shared.active_workers.load(Ordering::SeqCst) > 0
                        || shared.completion_pending.load(Ordering::SeqCst) > 0)
                {
                    let guard = shared
                        .completion_mutex
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let _ = shared
                        .completion_cv
                        .wait_timeout(guard, Duration::from_millis(25))
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if shared.cancel_requested.load(Ordering::SeqCst)
                        && shared.run_generation.load(Ordering::SeqCst) == my_gen
                        && (shared.active_workers.load(Ordering::SeqCst) > 0
                            || shared.completion_pending.load(Ordering::SeqCst) > 0)
                    {
                        shared.abort_in_flight_io();
                    }
                }
                shared.cancel_sweep_active.store(false, Ordering::SeqCst);
            });
    }

    fn mark_item_overwritten(&self, id: u64) {
        if let Ok(mut guard) = self.overwritten_item_ids.lock() {
            guard.insert(id);
        }
    }

    fn take_item_overwritten(&self, id: u64) -> bool {
        self.overwritten_item_ids
            .lock()
            .map(|mut guard| guard.remove(&id))
            .unwrap_or(false)
    }

    /// Runs `estimate_mode` and `sync_delete_first` on the first worker thread before any worker
    /// pops copy items, keeping `CopyEngine::start()` strictly non-blocking on the UI thread.
    fn ensure_preflight_complete(&self, options: &CopyOptions) {
        if !self.preflight_pending.load(Ordering::Acquire) {
            return;
        }
        if !self.preflight_claimed.swap(true, Ordering::AcqRel) {
            let roots = self
                .estimate_roots
                .lock()
                .map(|mut g| std::mem::take(&mut *g))
                .unwrap_or_default();
            if !roots.is_empty() && !self.cancel_requested.load(Ordering::SeqCst) {
                let estimate = crate::core::path_utils::estimate_paths(
                    &roots,
                    options.large_fetch,
                    Some(&self.cancel_requested),
                );
                let current_files = self.total_files.load(Ordering::SeqCst);
                let current_bytes = self.total_bytes.load(Ordering::SeqCst);
                self.total_files
                    .store(current_files.max(estimate.files), Ordering::SeqCst);
                self.total_bytes
                    .store(current_bytes.max(estimate.bytes), Ordering::SeqCst);
            }
            if options.transfer_mode.is_sync()
                && options.sync_delete_first
                && !options.dry_run
                && !self.cancel_requested.load(Ordering::SeqCst)
            {
                if options.sync_delete_confirmed {
                    self.finalize_sync_deletions(true);
                } else {
                    crate::platform::console::log_event(
                        "Engine",
                        "Sync delete first skipped: this run has no confirmation (unattended), so the \
                         destination was not pruned.",
                    );
                    record_failure_detail(
                        "sync-delete",
                        "Sync delete first was skipped: destination pruning needs confirmation and \
                         this run is unattended.",
                    );
                }
            }
            {
                let mut done = self
                    .preflight_done_mutex
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                *done = true;
            }
            self.preflight_pending.store(false, Ordering::Release);
            self.preflight_done_cv.notify_all();
            return;
        }
        let mut done = self
            .preflight_done_mutex
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        while !*done && !self.cancel_requested.load(Ordering::SeqCst) {
            let (guard, _) = self
                .preflight_done_cv
                .wait_timeout(done, Duration::from_millis(50))
                .unwrap_or_else(|p| p.into_inner());
            done = guard;
        }
    }

    /// Streams `path` through `FileHasher` with full cancel, pause, rate-limit, and chunk-level
    /// progress/speed reporting. Opens with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`
    /// so actively seeded/read files can be verified cleanly.
    fn hash_file_streaming(
        &self,
        item: &mut JobItem,
        path: &str,
        algo: crate::core::hash::HashAlgo,
        file_name: &str,
        progress_base: u64,
        progress_total: u64,
        count_bytes_toward_total: bool,
        streamed_bytes_accum: &mut u64,
    ) -> Result<Vec<u8>, u32> {
        if self.cancel_requested.load(Ordering::SeqCst) {
            return Err(ERROR_OPERATION_ABORTED.0);
        }
        let extended = to_extended_path(path);
        let wide = to_wide(&extended);
        let open_res = unsafe {
            CreateFileW(
                wide_ptr(&wide),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_SEQUENTIAL_SCAN,
                HANDLE(std::ptr::null_mut()),
            )
        }
        .or_else(|_| unsafe {
            CreateFileW(
                wide_ptr(&wide),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_SEQUENTIAL_SCAN
                    | windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
                HANDLE(std::ptr::null_mut()),
            )
        });
        let handle = open_res
            .map(ScopedHandle::new)
            .map_err(|_| {
                let err = last_error_code_local();
                if err != 0 {
                    err
                } else {
                    ERROR_READ_FAULT.0
                }
            })?;

        let mut hasher = crate::core::hash::FileHasher::new(algo);
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut paused_notified = false;
        let mut local_read: u64 = 0;

        loop {
            if self.is_paused.load(Ordering::Acquire) {
                self.wait_if_paused(item, &mut paused_notified);
            }
            if self.cancel_requested.load(Ordering::SeqCst) {
                return Err(ERROR_OPERATION_ABORTED.0);
            }

            let mut bytes_read = 0u32;
            if unsafe {
                ReadFile(
                    handle.get(),
                    Some(buffer.as_mut_slice()),
                    Some(&mut bytes_read),
                    None,
                )
            }
            .is_err()
            {
                let err = last_error_code_local();
                if self.cancel_requested.load(Ordering::SeqCst)
                    || err == ERROR_OPERATION_ABORTED.0
                {
                    return Err(ERROR_OPERATION_ABORTED.0);
                }
                return Err(if err != 0 {
                    err
                } else {
                    ERROR_READ_FAULT.0
                });
            }
            if bytes_read == 0 {
                break;
            }
            hasher
                .update(&buffer[..bytes_read as usize])
                .map_err(|_| ERROR_READ_FAULT.0)?;

            let chunk = bytes_read as u64;
            local_read += chunk;
            self.record_speed_sample(chunk);
            if count_bytes_toward_total {
                // Report half-weight when comparing 2 files (caller passes total = item.size and
                // we clamp completed_bytes contribution so completed_bytes never exceeds item.size).
                let target_contrib = if progress_total > 0 {
                    ((progress_base + local_read) * item.size / progress_total).min(item.size)
                } else {
                    local_read
                };
                if target_contrib > *streamed_bytes_accum {
                    let delta = target_contrib - *streamed_bytes_accum;
                    *streamed_bytes_accum = target_contrib;
                    item.bytes_transferred = target_contrib;
                    self.completed_bytes.fetch_add(delta, Ordering::SeqCst);
                }
                self.trigger_progress(
                    false,
                    item.id,
                    file_name,
                    *streamed_bytes_accum,
                    item.size,
                );
            }
            self.rate_limiter.acquire(chunk, &self.cancel_requested);
        }
        hasher.finish().map_err(|_| ERROR_READ_FAULT.0)
    }

    /// Read-only `VerifyOnly` support for Remote ↔ Local, Local ↔ Remote, and Remote ↔ Remote
    /// via temporary local staging file(s), fully cancellable and pausable, with guaranteed cleanup.
    fn execute_remote_verify_item(
        &self,
        item: &mut JobItem,
        source_endpoint: &RemoteEndpoint,
        destination_endpoint: &RemoteEndpoint,
        options: &CopyOptions,
    ) {
        let staging_dir = crate::core::relay::relay_staging_directory();
        if let Err(err) = std::fs::create_dir_all(&staging_dir) {
            item.state = ItemState::Failed;
            item.error_message = format!(
                "Verify staging directory '{}' could not be created: {err}",
                staging_dir.display()
            );
            self.failed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(item);
            return;
        }
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };
        let file_name = get_file_name(&item.source);
        let mut temp_files: Vec<String> = Vec::new();
        let make_temp = || -> String {
            staging_dir
                .join(format!(
                    "supercopy_verify_{}_{}.part",
                    unsafe { GetCurrentProcessId() },
                    STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
                ))
                .to_string_lossy()
                .into_owned()
        };

        let mut streamed_bytes: u64 = 0;

        let local_src_path: Result<String, String> = if source_endpoint.is_remote() {
            let tmp = make_temp();
            temp_files.push(tmp.clone());
            crate::core::relay::download_remote_to(
                source_endpoint,
                &tmp,
                &self.cancel_requested,
                pause_handle,
            )
            .map(|_| tmp)
        } else if file_exists(&item.source) {
            Ok(item.source.clone())
        } else {
            Err("Source file not found".to_owned())
        };

        let outcome: Result<Vec<u8>, Result<String, u32>> = match local_src_path {
            Err(e) => Err(Ok(e)),
            Ok(src_local) => {
                if self.cancel_requested.load(Ordering::SeqCst) {
                    Err(Err(ERROR_OPERATION_ABORTED.0))
                } else if item.destination.is_empty() {
                    let sz = get_file_size(&src_local).max(item.size);
                    self.hash_file_streaming(
                        item,
                        &src_local,
                        options.hash_algo,
                        &file_name,
                        0,
                        sz.max(1),
                        true,
                        &mut streamed_bytes,
                    )
                    .map_err(Err)
                } else {
                    let local_dst_path: Result<String, String> = if destination_endpoint.is_remote()
                    {
                        let tmp = make_temp();
                        temp_files.push(tmp.clone());
                        crate::core::relay::download_remote_to(
                            destination_endpoint,
                            &tmp,
                            &self.cancel_requested,
                            pause_handle,
                        )
                        .map(|_| tmp)
                    } else if file_exists(&item.destination) {
                        Ok(item.destination.clone())
                    } else {
                        Err("Destination file does not exist".to_owned())
                    };
                    match local_dst_path {
                        Err(e) => Err(Ok(e)),
                        Ok(dst_local) => {
                            let src_sz = get_file_size(&src_local);
                            let dst_sz = get_file_size(&dst_local);
                            if src_sz != dst_sz {
                                Err(Ok(format!(
                                    "Size mismatch: source is {src_sz} bytes, destination is {dst_sz} bytes"
                                )))
                            } else {
                                let total_hash_bytes = src_sz.saturating_add(dst_sz).max(1);
                                match self.hash_file_streaming(
                                    item,
                                    &src_local,
                                    options.hash_algo,
                                    &file_name,
                                    0,
                                    total_hash_bytes,
                                    true,
                                    &mut streamed_bytes,
                                ) {
                                    Err(code) => Err(Err(code)),
                                    Ok(h1) => match self.hash_file_streaming(
                                        item,
                                        &dst_local,
                                        options.hash_algo,
                                        &file_name,
                                        src_sz,
                                        total_hash_bytes,
                                        true,
                                        &mut streamed_bytes,
                                    ) {
                                        Err(code) => Err(Err(code)),
                                        Ok(h2) => {
                                            if crate::core::simd::compare_blocks_simd(&h1, &h2)
                                                .is_none()
                                            {
                                                Ok(h1)
                                            } else {
                                                Err(Err(ERROR_CRC.0))
                                            }
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }
        };

        for tmp in temp_files {
            let _ = self.remove_staging_file(&to_extended_path(&tmp));
        }

        match outcome {
            Ok(_) => {
                let remaining = item.size.saturating_sub(streamed_bytes);
                if remaining > 0 {
                    self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                }
                item.verified = true;
                item.bytes_transferred = item.size;
                item.state = ItemState::Done;
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                self.trigger_progress(false, item.id, &file_name, item.size, item.size);
            }
            Err(Err(code))
                if self.cancel_requested.load(Ordering::SeqCst)
                    || code == ERROR_OPERATION_ABORTED.0 =>
            {
                self.rollback_streamed_bytes(streamed_bytes);
                item.state = ItemState::Cancelled;
                item.error_code = ERROR_OPERATION_ABORTED.0;
                item.error_message = "Operation cancelled".to_owned();
                self.notify_item_status(item);
            }
            Err(Err(code)) => {
                self.rollback_streamed_bytes(streamed_bytes);
                let msg = if code == ERROR_CRC.0 {
                    format!(
                        "Checksum mismatch ({}): source and destination differ",
                        options.hash_algo.label()
                    )
                } else {
                    format!("Verification failed: {}", format_error_message(code))
                };
                self.classify_failure(item, code, &msg);
                self.notify_item_status(item);
            }
            Err(Ok(msg)) => {
                self.rollback_streamed_bytes(streamed_bytes);
                if self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_code = ERROR_OPERATION_ABORTED.0;
                    item.error_message = "Operation cancelled".to_owned();
                } else {
                    item.state = ItemState::Failed;
                    item.error_message = crate::core::remote::mask_url_password(&msg);
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
                self.notify_item_status(item);
            }
        }
    }

    /// Ensures `dir_path` exists, caching verified directories per run in `ParentDirCache`.
    fn ensure_directory_cached(&self, dir_path: &str) -> bool {
        self.parent_dir_cache.ensure_exists(dir_path)
    }

    /// Fast-path parent directory ensure using per-worker `scratch.last_parent` before touching
    /// the shared `ParentDirCache` `RwLock`.
    fn ensure_parent_dir_for_dest(&self, destination: &str, scratch: &mut WorkerScratch<'_>) -> bool {
        let parent = parent_dir_slice(destination);
        if parent.is_empty() {
            return true;
        }
        if parent == scratch.last_parent {
            return true;
        }
        if self.parent_dir_cache.ensure_exists(parent) {
            scratch.last_parent.clear();
            scratch.last_parent.push_str(parent);
            true
        } else {
            false
        }
    }

    fn pause_internal(&self) {
        if !self.is_running.load(Ordering::SeqCst)
            || self.is_paused.load(Ordering::SeqCst)
            || self.cancel_requested.load(Ordering::SeqCst)
        {
            return;
        }
        if self.pause_event.is_valid() {
            let _ = unsafe { ResetEvent(self.pause_event.get()) };
        }
        self.is_paused.store(true, Ordering::SeqCst);
        self.state_machine.transition_to(EngineState::Paused);
    }

    #[inline]
    fn record_skipped_file(&self, size: u64) {
        self.skipped_files.fetch_add(1, Ordering::SeqCst);
        if size > 0 {
            self.skipped_bytes.fetch_add(size, Ordering::SeqCst);
        }
    }

    #[inline]
    fn effective_total_bytes(&self) -> u64 {
        let total = self.total_bytes.load(Ordering::SeqCst);
        let skipped = self.skipped_bytes.load(Ordering::SeqCst);
        total.saturating_sub(skipped)
    }

    fn resume_internal(&self) {
        if !self.is_paused.load(Ordering::SeqCst) {
            return;
        }
        self.is_paused.store(false, Ordering::SeqCst);
        self.state_machine.transition_to(EngineState::Copying);
        if self.pause_event.is_valid() {
            let _ = unsafe { SetEvent(self.pause_event.get()) };
        }
    }

    /// Test-only deterministic pause/cancel barrier (see the engine unit tests).
    #[cfg(test)]
    fn run_test_barriers(&self) {
        if self
            .test_pause_on_next_progress
            .swap(false, Ordering::SeqCst)
        {
            self.pause_internal();
        }
        if self
            .test_cancel_on_next_progress
            .swap(false, Ordering::SeqCst)
        {
            self.cancel();
        }
    }

    /// Integration-test seam: cancel the run right after this item's next chunk is written.
    ///
    /// Unlike the wall-clock polling in older tests this is worker-driven and load-independent;
    /// it is gated by item id so other concurrently running copies are never affected.
    fn maybe_cancel_after_first_chunk(&self, item_id: u64) {
        if CANCEL_AFTER_FIRST_CHUNK_ITEM.load(Ordering::SeqCst) == item_id
            && CANCEL_AFTER_FIRST_CHUNK_ITEM
                .compare_exchange(item_id, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            self.cancel();
        }
    }

    fn classify_failure(&self, item: &mut JobItem, error_code: u32, message: &str) -> bool {
        if self.cancel_requested.load(Ordering::SeqCst) || error_code == ERROR_OPERATION_ABORTED.0 {
            item.state = ItemState::Cancelled;
            item.error_code = error_code;
            item.error_message = "Operation cancelled".to_owned();
            return true;
        }
        item.state = ItemState::Failed;
        item.error_code = error_code;
        item.error_message = message.to_owned();
        self.failed_files.fetch_add(1, Ordering::SeqCst);
        false
    }

    /// Classifies a transport success that completed after a cancel landed.
    ///
    /// Every transport (FTP/FTPS, WebDAV/WebDAVS, SFTP, NFSv3) and the relay now report the same
    /// thing: the bytes reached the destination, but the run was cancelled, so the item is
    /// `Cancelled` (not `Done`) and a Move must never delete the source. Returns `true` when the
    /// caller must stop processing this item.
    fn transport_result_after_cancel(&self, item: &mut JobItem, bytes: u64) -> bool {
        if !self.cancel_requested.load(Ordering::SeqCst) {
            return false;
        }
        item.bytes_transferred = bytes;
        item.state = ItemState::Cancelled;
        item.error_message = "Operation cancelled".to_owned();
        self.notify_item_status(item);
        true
    }

    /// Records a non-fatal post-transfer warning on the item and in the run log.
    ///
    /// A remote `Move` whose source cannot be deleted still delivered every byte, so the item
    /// stays `Done`; the failed source delete is reported instead of being swallowed.
    fn warn_item(&self, item: &mut JobItem, message: String) {
        if let Ok(mut guard) = self.transfer_log.lock() {
            if let Some(log) = guard.as_mut() {
                log.record_warning(&item.source, &message);
            }
        }
        if item.error_message.is_empty() {
            item.error_message = format!("Warning: {message}");
        } else {
            item.error_message.push_str(&format!("; warning: {message}"));
        }
    }

    fn notify_item_status(&self, item: &JobItem) {
        // NonStop off (the FastCopy default) stops scheduling new items after the first failure;
        // NonStop on keeps processing the remaining queue. The flag is per-item gated through the
        // item state so success notifications are unaffected.
        if item.state == ItemState::Failed
            && !self.non_stop_mode.load(Ordering::SeqCst)
            && !self.stop_on_error.swap(true, Ordering::SeqCst)
        {
            self.queue.shutdown();
            self.notify_queue_gates();
        }
        if item.state == ItemState::Failed && !item.error_message.is_empty() {
            record_failure_detail(&item.source, &item.error_message);
        }
        // Per-item file log (UI-free). Done/Failed are terminal states, so each item is logged once.
        // Fast atomic guard skips both mutex locks when logging is disabled.
        if matches!(item.state, ItemState::Done | ItemState::Failed)
            && self.has_transfer_log.load(Ordering::Acquire)
        {
            let hash_request = if item.state == ItemState::Done {
                self.transfer_log.lock().ok().and_then(|guard| {
                    let log = guard.as_ref()?;
                    let cfg = log.config();
                    if cfg.verbosity > 0 && (cfg.log_src_hash || cfg.verbosity >= 2) {
                        Some(cfg.hash_algo)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let precomputed_hash = hash_request.and_then(|algo| {
                let candidate = if !is_remote_url(&item.source) && file_exists(&item.source) {
                    Some(item.source.as_str())
                } else if !is_remote_url(&item.destination) && file_exists(&item.destination) {
                    Some(item.destination.as_str())
                } else {
                    None
                };
                candidate.and_then(|path| {
                    hash_file_cancellable(path, algo, &self.cancel_requested).ok()
                })
            });
            if let Ok(mut guard) = self.transfer_log.lock() {
                if let Some(log) = guard.as_mut() {
                    match item.state {
                        ItemState::Done => log.record_success_with_hash(
                            &item.source,
                            &item.destination,
                            item.bytes_transferred,
                            precomputed_hash.as_deref(),
                        ),
                        ItemState::Failed => {
                            log.record_failure(&item.source, &item.error_message)
                        }
                        _ => {}
                    }
                }
            }
        }
        // Crash-safe resume journal checkpoint + undo transaction log (Features #1 & #5).
        if item.state == ItemState::Done {
            if self.has_resume_journal.load(Ordering::Acquire) {
                if let Ok(mut guard) = self.resume_journal.lock() {
                    if let Some(journal) = guard.as_mut() {
                        let _ = journal.record_completed(item);
                    }
                }
            }
            if self.undo_recording_enabled.load(Ordering::Acquire)
                && !is_remote_url(&item.source)
                && !is_remote_url(&item.destination)
            {
                let was_overwritten = self.take_item_overwritten(item.id);
                let is_move = item.kind == JobKind::Move
                    || self.options_snapshot().transfer_mode.is_move();
                if let Ok(mut guard) = self.undo_log.lock() {
                    if let Some(undo) = guard.as_mut() {
                        if item.is_directory {
                            if !was_overwritten {
                                let _ = undo.record(&crate::core::undo::UndoAction::CreatedDir {
                                    dest: item.destination.clone(),
                                });
                            }
                        } else if is_move {
                            let _ = undo.record(&crate::core::undo::UndoAction::MovedFile {
                                from: item.source.clone(),
                                to: item.destination.clone(),
                            });
                        } else if !was_overwritten {
                            let _ = undo.record(&crate::core::undo::UndoAction::CreatedFile {
                                dest: item.destination.clone(),
                            });
                        }
                    }
                }
            }
        }
        if self.has_item_status_callback.load(Ordering::Acquire) {
            let suppress_intermediate = self.total_files.load(Ordering::Relaxed) > 1_000
                && !item.is_directory
                && item.size <= 256 * 1024
                && matches!(item.state, ItemState::Queued | ItemState::Copying);
            if !suppress_intermediate {
                let callback = self.lock_callbacks().item_status.clone();
                if let Some(callback) = callback {
                    let _ = catch_unwind(AssertUnwindSafe(|| callback(item)));
                }
            }
        }
    }

    /// Writes an ACL copy diagnostic to the per-run file log (`log_acl_errors`).
    fn log_acl_error(&self, source: &str, error: &str) {
        if let Ok(mut guard) = self.transfer_log.lock() {
            if let Some(log) = guard.as_mut() {
                log.record_acl_error(source, error);
            }
        }
    }

    /// Writes an alternate-stream diagnostic to the per-run file log (`log_ads_errors`).
    fn log_ads_error(&self, source: &str, error: &str) {
        if let Ok(mut guard) = self.transfer_log.lock() {
            if let Some(log) = guard.as_mut() {
                log.record_ads_error(source, error);
            }
        }
    }

    fn throttle_stream_delta(&self, last_bytes: &mut u64, bytes_now: u64) {
        let delta = bytes_now.saturating_sub(*last_bytes);
        *last_bytes = bytes_now;
        if delta > 0 {
            self.rate_limiter.acquire(delta, &self.cancel_requested);
            self.completed_bytes.fetch_add(delta, Ordering::SeqCst);
            self.record_speed_sample(delta);
        }
    }

    fn rollback_streamed_bytes(&self, streamed: u64) {
        if streamed > 0 {
            let _ = self.completed_bytes.try_update(
                Ordering::SeqCst,
                Ordering::SeqCst,
                |cur| Some(cur.saturating_sub(streamed)),
            );
        }
    }

    fn record_speed_sample(&self, bytes_transferred: u64) {
        if bytes_transferred == 0 {
            return;
        }
        self.pending_speed_bytes
            .fetch_add(bytes_transferred, Ordering::Relaxed);
        let now_ns = self.clock_origin.elapsed().as_nanos() as i64;
        let last_ns = self.last_speed_flush_ns.load(Ordering::Relaxed);
        if now_ns - last_ns < SPEED_SAMPLE_COALESCE_NS {
            return;
        }
        if self
            .last_speed_flush_ns
            .compare_exchange(last_ns, now_ns, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        self.flush_pending_speed_samples();
    }

    fn flush_pending_speed_samples(&self) {
        let pending_bytes = self.pending_speed_bytes.swap(0, Ordering::AcqRel);
        let completed_now = self
            .completed_files
            .load(Ordering::Relaxed)
            .saturating_add(self.skipped_files.load(Ordering::Relaxed));
        let now = Instant::now();

        let pending_files = {
            let mut ema = self
                .ema_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let delta = completed_now.saturating_sub(ema.last_observed_files);
            ema.last_observed_files = completed_now;
            delta
        };

        if pending_bytes == 0 && pending_files == 0 {
            return;
        }
        let mut samples = self
            .speed_samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        samples.push_back(SpeedSample {
            time: now,
            bytes: pending_bytes,
            files: pending_files,
        });
        while let Some(front) = samples.front() {
            if now.duration_since(front.time) > Duration::from_millis(1000) {
                samples.pop_front();
            } else {
                break;
            }
        }
    }

    fn calculate_speed_and_eta(&self) -> (f64, f64) {
        self.flush_pending_speed_samples();
        let mut speed_bps = 0.0f64;
        let mut eta_seconds = -1.0f64;
        let (oldest, total_bytes_in_window, total_files_in_window) = {
            let samples = self
                .speed_samples
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match samples.front() {
                Some(front) => {
                    let mut b = 0u64;
                    let mut f = 0u64;
                    for sample in samples.iter() {
                        b = b.saturating_add(sample.bytes);
                        f = f.saturating_add(sample.files);
                    }
                    (front.time, b, f)
                }
                None => return (speed_bps, eta_seconds),
            }
        };

        let now = Instant::now();
        let mut elapsed_ms = now.duration_since(oldest).as_millis() as i64;
        if elapsed_ms < 100 {
            elapsed_ms = 100; // avoid division by zero or huge spikes
        }
        let inst_bps = total_bytes_in_window as f64 * 1000.0 / elapsed_ms as f64;
        let inst_fps = total_files_in_window as f64 * 1000.0 / elapsed_ms as f64;

        let (ema_bps, ema_fps) = {
            let mut ema = self
                .ema_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dt = ema
                .last_update
                .map(|prev| now.duration_since(prev).as_secs_f64())
                .unwrap_or(EMA_TAU_SECS);
            let alpha = 1.0 - (-dt.max(0.01) / EMA_TAU_SECS).exp();
            if ema.last_update.is_none() {
                ema.ema_bps = inst_bps;
                ema.ema_fps = inst_fps;
            } else {
                ema.ema_bps = alpha * inst_bps + (1.0 - alpha) * ema.ema_bps;
                ema.ema_fps = alpha * inst_fps + (1.0 - alpha) * ema.ema_fps;
            }
            ema.last_update = Some(now);
            (ema.ema_bps, ema.ema_fps)
        };

        speed_bps = if ema_bps > 0.0 { ema_bps } else { inst_bps };

        let total_bytes = self.effective_total_bytes();
        let completed_bytes = self.completed_bytes.load(Ordering::SeqCst);
        let rem_bytes = total_bytes.saturating_sub(completed_bytes);

        let total_files = self.total_files.load(Ordering::SeqCst);
        let done_files = self
            .completed_files
            .load(Ordering::SeqCst)
            .saturating_add(self.skipped_files.load(Ordering::SeqCst))
            .saturating_add(self.failed_files.load(Ordering::SeqCst));
        let rem_files = total_files.saturating_sub(done_files);

        let byte_eta = if rem_bytes > 0 && speed_bps > 1.0 {
            rem_bytes as f64 / speed_bps
        } else {
            0.0
        };
        let file_eta = if rem_files > 0 && ema_fps > 0.1 {
            rem_files as f64 / ema_fps
        } else {
            0.0
        };
        let combined = byte_eta.max(file_eta);
        if combined > 0.0 {
            eta_seconds = combined;
        }
        (speed_bps, eta_seconds)
    }

    fn progress(&self) -> CopyProgress {
        let (speed, eta) = self.calculate_speed_and_eta();
        let total = self.effective_total_bytes();
        let completed = self.completed_bytes.load(Ordering::SeqCst);
        CopyProgress {
            total_files: self.total_files.load(Ordering::SeqCst),
            completed_files: self.completed_files.load(Ordering::SeqCst),
            failed_files: self.failed_files.load(Ordering::SeqCst),
            skipped_files: self.skipped_files.load(Ordering::SeqCst),
            total_bytes: total,
            // Safety net for the UI/log: verification I/O must never make the progress counter
            // exceed the planned total (that produced "20.3 GB / 10.1 GB").
            completed_bytes: if total > 0 {
                completed.min(total)
            } else {
                completed
            },
            current_speed_bps: speed,
            current_files_per_sec: self.ema_state.lock().unwrap_or_else(|p| p.into_inner()).ema_fps,
            scan_complete: self.queue.is_sealed() || self.queue.is_shutdown(),
            eta_seconds: if self.queue.is_sealed() { eta } else { -1.0 },
            ..CopyProgress::default()
        }
    }

    fn trigger_progress(
        &self,
        force: bool,
        current_file_id: u64,
        current_file_name: &str,
        current_file_bytes: u64,
        current_file_size: u64,
    ) {
        if !force {
            let now_ns = self.clock_origin.elapsed().as_nanos() as i64;
            let last_ns = self.last_progress_report_ns.load(Ordering::Relaxed);
            if now_ns - last_ns < PROGRESS_THROTTLE_NS {
                return;
            }
            if self
                .reporting_progress
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                return;
            }
            self.last_progress_report_ns
                .store(now_ns, Ordering::Relaxed);
        }

        let (speed, eta) = self.calculate_speed_and_eta();
        let total = self.effective_total_bytes();
        let completed = self.completed_bytes.load(Ordering::SeqCst);
        let progress = CopyProgress {
            total_files: self.total_files.load(Ordering::SeqCst),
            completed_files: self.completed_files.load(Ordering::SeqCst),
            failed_files: self.failed_files.load(Ordering::SeqCst),
            skipped_files: self.skipped_files.load(Ordering::SeqCst),
            total_bytes: total,
            completed_bytes: if total > 0 { completed.min(total) } else { completed },
            current_speed_bps: speed,
            current_files_per_sec: self.ema_state.lock().unwrap_or_else(|p| p.into_inner()).ema_fps,
            scan_complete: self.queue.is_sealed() || self.queue.is_shutdown(),
            eta_seconds: if self.queue.is_sealed() { eta } else { -1.0 },
            current_file_id,
            current_file_name: current_file_name.to_owned(),
            current_file_bytes,
            current_file_size,
        };

        let callback = self.lock_callbacks().progress.clone();
        if let Some(callback) = callback {
            // A faulty progress callback must not break the transfer (P2-3).
            let _ = catch_unwind(AssertUnwindSafe(|| callback(&progress)));
        }

        // Deterministic pause/cancel barriers for unit tests (mirrors the C++ test harness's
        // progress callback, which requests Pause/Cancel from inside the callback).
        #[cfg(test)]
        if self.completed_bytes.load(Ordering::SeqCst) > 0 {
            self.run_test_barriers();
        }

        if !force {
            self.reporting_progress.store(false, Ordering::SeqCst);
        }
    }

    fn wait_if_paused(&self, item: &mut JobItem, paused_notified: &mut bool) {
        loop {
            if self.cancel_requested.load(Ordering::SeqCst) {
                return;
            }

            if self.is_paused.load(Ordering::SeqCst) {
                if !*paused_notified {
                    item.state = ItemState::Paused;
                    self.notify_item_status(item);
                    *paused_notified = true;
                }
            } else if *paused_notified {
                item.state = ItemState::Copying;
                self.notify_item_status(item);
                *paused_notified = false;
            }

            if !self.pause_event.is_valid() {
                // Emergency fallback: never busy-spin when the pause event is unusable (P2-14).
                unsafe { Sleep(10) };
                continue;
            }

            // SAFETY: the event handle is valid.
            let wait_result = unsafe { WaitForSingleObject(self.pause_event.get(), 50) };
            if wait_result == WAIT_OBJECT_0 {
                if *paused_notified {
                    item.state = ItemState::Copying;
                    self.notify_item_status(item);
                    *paused_notified = false;
                }
                return;
            }
            if wait_result == WAIT_FAILED {
                unsafe { Sleep(10) };
            }
            // WAIT_TIMEOUT: loop, re-checking pause/cancel every 50 ms.
        }
    }

    fn process_item(
        &self,
        mut item: JobItem,
        buffer: &mut [u8],
        options: &CopyOptions,
        scratch: &mut WorkerScratch<'_>,
    ) {
        // Per-item Queued state before work starts (P2-13).
        item.state = ItemState::Queued;
        self.notify_item_status(&item);

        // Remote→remote (FTP/FTPS ↔ WebDAV/WebDAVS): relay through a local staging file. Handled
        // first, before any local file API (including the symlink probe), so an
        // `ftp://`/`webdav://` URL is never handed to std::fs or a Win32 file function. Directory
        // items keep the existing directory path.
        if !item.is_directory && is_remote_url(&item.source) && is_remote_url(&item.destination) {
            let source_endpoint = RemoteEndpoint::parse(&item.source);
            let destination_endpoint = RemoteEndpoint::parse(&item.destination);
            if source_endpoint.is_remote() && destination_endpoint.is_remote() {
                self.execute_remote_relay_transfer(
                    &mut item,
                    &source_endpoint,
                    &destination_endpoint,
                    options,
                );
                return;
            }
        }

        // SymlinkPolicy::CopyAsLink: recreate the link itself instead of copying target bytes.
        // The scanner emits one item per link for this policy; the source is re-checked here so a
        // link that appeared/changed after the scan still follows the configured policy. Remote
        // URLs are excluded because probing them would hand the URL to a local file API.
        if options.symlink_policy == SymlinkPolicy::CopyAsLink
            && !is_remote_url(&item.source)
            && is_reparse_point(&item.source)
        {
            self.process_link_item(item, options);
            return;
        }

        if item.is_directory {
            self.process_directory_item(item, options);
        } else {
            self.process_file_item(item, buffer, options, scratch);
        }
    }

    /// Handles one symbolic link / junction item for [`SymlinkPolicy::CopyAsLink`].
    ///
    /// The destination is recreated as a link (no target bytes are read or written, so the item
    /// transfers 0 bytes). A missing `SeCreateSymbolicLinkPrivilege` is reported through
    /// [`describe_link_copy_error`] instead of failing with a raw Win32 code. On a Move only the
    /// source link is removed; the link target is never touched.
    fn process_link_item(&self, mut item: JobItem, options: &CopyOptions) {
        item.state = ItemState::Copying;
        self.notify_item_status(&item);

        if options.dry_run {
            item.bytes_transferred = 0;
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        if options.transfer_mode.is_delete() {
            match delete_link_only(&item.source) {
                Ok(()) => {
                    item.state = ItemState::Done;
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                }
                Err(error) => {
                    self.classify_failure(
                        &mut item,
                        error,
                        &format!(
                            "Could not delete the link itself: {}",
                            format_error_message(error)
                        ),
                    );
                }
            }
            self.notify_item_status(&item);
            return;
        }

        if options.transfer_mode.is_verify() {
            // A link has no content of its own to hash; recreating/verifying it is a no-op.
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        if is_same_reparse_point(&item.source, &item.destination) {
            item.state = ItemState::Failed;
            item.error_code = ERROR_SHARING_VIOLATION.0;
            item.error_message = "Source and destination refer to the same link".to_owned();
            self.failed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        let mut destination = item.destination.clone();
        let destination_exists = is_reparse_point(&destination)
            || file_exists(&destination)
            || directory_exists(&destination);
        if !destination_exists
            && matches!(
                options.transfer_mode,
                TransferMode::ExistSizeDate | TransferMode::ExistNewer
            )
        {
            item.state = ItemState::Skipped;
            self.skipped_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }
        if destination_exists {
            let effective_conflict = if options.conflict == crate::core::types::ConflictPolicy::Ask
            {
                crate::core::types::ConflictPolicy::Overwrite
            } else {
                options.conflict
            };
            let no_overwrite = matches!(
                options.transfer_mode,
                TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
            );
            if no_overwrite || effective_conflict == crate::core::types::ConflictPolicy::Skip {
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                return;
            }
            match effective_conflict {
                crate::core::types::ConflictPolicy::Skip => unreachable!(),
                crate::core::types::ConflictPolicy::Rename => {
                    let parent = get_parent_directory(&destination);
                    destination = crate::core::rename::generate_unique_renamed_path(
                        &item.source,
                        &parent,
                        &options.rename_template,
                        item.size,
                    );
                    item.destination = destination.clone();
                }
                _ => {
                    // Overwrite: remove the existing file/link/empty directory first so the link
                    // can be created. Never recurse into an existing directory.
                    if let Err(error) = delete_link_only(&destination) {
                        self.classify_failure(
                            &mut item,
                            error,
                            &format!(
                                "Could not replace the existing destination with a link: {}",
                                format_error_message(error)
                            ),
                        );
                        self.notify_item_status(&item);
                        return;
                    }
                }
            }
        }

        if !ensure_directory_exists(&get_parent_directory(&destination)) {
            let error = last_error_code();
            self.classify_failure(
                &mut item,
                error,
                &format!(
                    "Could not create the destination folder for the link: {}",
                    format_error_message(error)
                ),
            );
            self.notify_item_status(&item);
            return;
        }

        match create_link_copy(&item.source, &destination) {
            Ok(()) => {
                if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                    if let Err(error) = delete_link_only(&item.source) {
                        item.state = ItemState::Failed;
                        item.error_code = error;
                        item.error_message = format!(
                            "The link was recreated, but the source link could not be removed: {}",
                            format_error_message(error)
                        );
                        self.failed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        return;
                    }
                }
                item.bytes_transferred = 0;
                item.state = ItemState::Done;
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                self.trigger_progress(
                    false,
                    item.id,
                    &get_file_name(&item.source),
                    0,
                    item.size,
                );
            }
            Err(error) => {
                item.state = ItemState::Failed;
                item.error_code = error;
                item.error_message = format!(
                    "{} (destination: '{}')",
                    describe_link_copy_error(error),
                    destination
                );
                self.failed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
            }
        }
    }

    fn process_directory_item(&self, mut item: JobItem, options: &CopyOptions) {
        item.state = ItemState::Copying;
        self.notify_item_status(&item);

        // Dry Run / Listing Mode: zero disk or remote mutation (never create, move, or queue
        // directories for deletion).
        if options.dry_run {
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        // Remote directory items never touch local file APIs: SFTP/FTP/WebDAV URLs are handled
        // by their transport clients (creation, removal) and `Move` sources are queued for the
        // remote-aware finaliser.
        let source_endpoint = RemoteEndpoint::parse(&item.source);
        let destination_endpoint = RemoteEndpoint::parse(&item.destination);
        if source_endpoint.is_remote() || destination_endpoint.is_remote() {
            self.process_remote_directory_item(&mut item, options);
            return;
        }

        if options.transfer_mode.is_delete() {
            self.directory_moves
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(item.clone());
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        if options.transfer_mode.is_verify() {
            if !item.destination.is_empty() && !directory_exists(&item.destination) {
                self.classify_failure(
                    &mut item,
                    ERROR_PATH_NOT_FOUND.0,
                    "Destination directory does not exist",
                );
                self.notify_item_status(&item);
                return;
            }
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        let dest_already_exists = directory_exists(&item.destination);
        if !dest_already_exists
            && matches!(
                options.transfer_mode,
                TransferMode::ExistSizeDate | TransferMode::ExistNewer
            )
        {
            item.state = ItemState::Skipped;
            self.skipped_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }
        if dest_already_exists {
            self.mark_item_overwritten(item.id);
        }

        let source_extended = to_extended_path(&item.source);
        let destination_extended = to_extended_path(&item.destination);
        let is_move = item.kind == JobKind::Move || options.transfer_mode.is_move();

        if options.skip_empty_dirs && is_directory_empty(&item.source) {
            item.state = ItemState::Skipped;
            self.skipped_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        let is_leaf = self
            .leaf_directory_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&item.id);

        // Same-volume Move of an empty leaf directory: a single rename (DESIGN 7.4).
        if is_move
            && is_leaf
            && is_same_volume(&item.source, &item.destination)
            && !dest_already_exists
            && is_directory_empty(&item.source)
        {
            let source_wide = to_wide(&source_extended);
            let destination_wide = to_wide(&destination_extended);
            // SAFETY: both paths are NUL-terminated.
            if unsafe {
                MoveFileExW(
                    wide_ptr(&source_wide),
                    wide_ptr(&destination_wide),
                    MOVE_FILE_FLAGS(0),
                )
            }
            .is_ok()
            {
                item.state = ItemState::Done;
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                return;
            }
            // Fall through: copy the directory and delete the source via finalize.
        }

        if !self.ensure_directory_cached(&item.destination) {
            let create_error = last_error_code();
            item.state = ItemState::Failed;
            item.error_code = create_error;
            item.error_message = format!(
                "Could not create destination directory: {}",
                format_error_message(create_error)
            );
            self.failed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            return;
        }

        // Record the source directory only after the destination exists (P2-28).
        if is_move {
            self.directory_moves
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(item.clone());
        }

        if options.preserve_timestamps {
            copy_timestamps(&item.source, &item.destination);
        }
        if options.preserve_attributes {
            copy_attributes(&item.source, &item.destination);
        }

        item.state = ItemState::Done;
        self.completed_files.fetch_add(1, Ordering::SeqCst);
        self.notify_item_status(&item);
    }

    fn filetime_to_u64(ft: &windows::Win32::Foundation::FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    fn compare_file_mtime_and_size(
        source: &str,
        destination: &str,
        source_size: u64,
        tolerance_ms: u32,
        dst_grace: bool,
        dest_meta: Option<&WIN32_FILE_ATTRIBUTE_DATA>,
    ) -> Result<(bool, bool), u32> {
        let (dest_size, dst_ts_opt) = if let Some(meta) = dest_meta {
            let sz = ((meta.nFileSizeHigh as u64) << 32) | meta.nFileSizeLow as u64;
            (sz, Some(Self::filetime_to_u64(&meta.ftLastWriteTime)))
        } else {
            (
                get_file_size(destination),
                get_timestamps(destination).map(|d| Self::filetime_to_u64(&d.last_write)),
            )
        };
        let src_ts = get_timestamps(source);
        let (src_mtime, dst_mtime) = match (src_ts, dst_ts_opt) {
            (Some(s), Some(d_mtime)) => (Self::filetime_to_u64(&s.last_write), d_mtime),
            _ => {
                let err = last_error_code();
                return Err(if err != 0 { err } else { ERROR_READ_FAULT.0 });
            }
        };
        // FILETIME ticks are 100 ns: 2 s base (FAT granularity) + user tolerance.
        let tolerance = 20_000_000i64 + tolerance_ms as i64 * 10_000;
        let diff = src_mtime as i64 - dst_mtime as i64;
        const ONE_HOUR: i64 = 36_000_000_000;
        let within = |d: i64| d.abs() <= tolerance;
        let same_time = within(diff)
            || (dst_grace && (within(diff - ONE_HOUR) || within(diff + ONE_HOUR)));
        let same_size_and_mtime = (source_size == dest_size) && same_time;
        let source_is_newer = diff > tolerance && !(dst_grace && within(diff - ONE_HOUR));
        Ok((same_size_and_mtime, source_is_newer))
    }

    fn process_file_item(
        &self,
        mut item: JobItem,
        buffer: &mut [u8],
        options: &CopyOptions,
        scratch: &mut WorkerScratch<'_>,
    ) {
        item.state = ItemState::Copying;
        self.notify_item_status(&item);

        if options.transfer_mode.is_delete() {
            if options.dry_run {
                let actual_size = item.size;
                item.bytes_transferred = actual_size;
                item.state = ItemState::Done;
                self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                self.trigger_progress(false, item.id, &get_file_name(&item.source), actual_size, actual_size);
                return;
            }

            let source_endpoint = RemoteEndpoint::parse(&item.source);
            if source_endpoint.is_remote() {
                // Remote delete: only the transport client sees the URL; no local file API does.
                match self.remove_remote_file_path(&source_endpoint) {
                    Ok(()) => {
                        let actual_size = item.size;
                        item.bytes_transferred = actual_size;
                        item.state = ItemState::Done;
                        self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        self.trigger_progress(false, item.id, &get_file_name(&item.source), actual_size, actual_size);
                    }
                    Err(error) => {
                        item.state = ItemState::Failed;
                        item.error_message = format!("Could not delete the remote file: {}", error);
                        self.failed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                    }
                }
                return;
            }

            if options.use_recycle_bin && !options.wipe_and_delete && !options.nsa_wipe {
                match crate::core::browser::recycle_local_entry(&item.source) {
                    Ok(()) => {
                        let actual_size = item.size;
                        item.bytes_transferred = actual_size;
                        item.state = ItemState::Done;
                        self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        self.trigger_progress(false, item.id, &get_file_name(&item.source), actual_size, actual_size);
                    }
                    Err(err_msg) => {
                        self.classify_failure(&mut item, ERROR_ACCESS_DENIED.0, &err_msg);
                        self.notify_item_status(&item);
                    }
                }
                return;
            }

            let source_extended = to_extended_path(&item.source);
            let delete_error = match secure_delete_file_cancellable(
                &source_extended,
                options.wipe_and_delete,
                options.nsa_wipe,
                Some(&self.cancel_requested),
            ) {
                Ok(()) => 0,
                Err(err) => err,
            };

            if self.cancel_requested.load(Ordering::SeqCst)
                || delete_error == ERROR_OPERATION_ABORTED.0
            {
                item.state = ItemState::Cancelled;
                item.error_code = ERROR_OPERATION_ABORTED.0;
                item.error_message = "Operation cancelled".to_owned();
                self.notify_item_status(&item);
                return;
            }

            if delete_error == 0 || delete_error == ERROR_FILE_NOT_FOUND.0 {
                let actual_size = item.size;
                item.bytes_transferred = actual_size;
                item.state = ItemState::Done;
                self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                self.trigger_progress(false, item.id, &get_file_name(&item.source), actual_size, actual_size);
            } else {
                self.classify_failure(
                    &mut item,
                    delete_error,
                    &format!(
                        "Could not delete source file: {}",
                        format_error_message(delete_error)
                    ),
                );
                self.notify_item_status(&item);
            }
            return;
        }

        // Any remote endpoint (FTP/FTPS, WebDAV/WebDAVS, SFTP) is handled before local file APIs
        // so an `sftp://` URL can never reach `file_exists`, `is_same_path` or any Win32 call.
        if is_remote_url(&item.source) || is_remote_url(&item.destination) {
            let source_endpoint = RemoteEndpoint::parse(&item.source);
            let destination_endpoint = RemoteEndpoint::parse(&item.destination);
            if source_endpoint.is_remote() || destination_endpoint.is_remote() {
                if options.transfer_mode.is_verify() {
                    self.execute_remote_verify_item(
                        &mut item,
                        &source_endpoint,
                        &destination_endpoint,
                        options,
                    );
                    return;
                }
                if options.dry_run {
                    let actual_size = item.size;
                    item.bytes_transferred = actual_size;
                    item.state = ItemState::Done;
                    self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(&item);
                    self.trigger_progress(false, item.id, &get_file_name(&item.source), actual_size, actual_size);
                    return;
                }
                self.execute_ftp_transfer(&mut item, options, scratch);
                return;
            }
        }

        if options.transfer_mode.is_verify() {
            if self.cancel_requested.load(Ordering::SeqCst) {
                item.state = ItemState::Cancelled;
                item.error_code = ERROR_OPERATION_ABORTED.0;
                item.error_message = "Operation cancelled".to_owned();
                self.notify_item_status(&item);
                return;
            }
            if !file_exists(&item.source) {
                self.classify_failure(
                    &mut item,
                    ERROR_FILE_NOT_FOUND.0,
                    "Source file not found",
                );
                self.notify_item_status(&item);
                return;
            }

            let file_name = get_file_name(&item.source);
            let mut streamed_bytes: u64 = 0;

            if item.destination.is_empty() {
                // Verify source file alone (fully cancellable, pausable, live progress & speed).
                let total_sz = item.size.max(get_file_size(&item.source)).max(1);
                let src_path = item.source.clone();
                match self.hash_file_streaming(
                    &mut item,
                    &src_path,
                    options.hash_algo,
                    &file_name,
                    0,
                    total_sz,
                    true,
                    &mut streamed_bytes,
                ) {
                    Ok(_hash) => {
                        let actual_size = item.size;
                        let rem = actual_size.saturating_sub(streamed_bytes);
                        if rem > 0 {
                            self.completed_bytes.fetch_add(rem, Ordering::SeqCst);
                        }
                        item.verified = true;
                        item.bytes_transferred = actual_size;
                        item.state = ItemState::Done;
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        self.trigger_progress(false, item.id, &file_name, actual_size, actual_size);
                    }
                    Err(err)
                        if self.cancel_requested.load(Ordering::SeqCst)
                            || err == ERROR_OPERATION_ABORTED.0 =>
                    {
                        self.rollback_streamed_bytes(streamed_bytes);
                        item.state = ItemState::Cancelled;
                        item.error_code = ERROR_OPERATION_ABORTED.0;
                        item.error_message = "Operation cancelled".to_owned();
                        self.notify_item_status(&item);
                    }
                    Err(err) => {
                        self.rollback_streamed_bytes(streamed_bytes);
                        self.classify_failure(
                            &mut item,
                            err,
                            &format!("Source file verification failed: {}", format_error_message(err)),
                        );
                        self.notify_item_status(&item);
                    }
                }
                return;
            }

            if !file_exists(&item.destination) {
                self.classify_failure(
                    &mut item,
                    ERROR_FILE_NOT_FOUND.0,
                    "Destination file does not exist",
                );
                self.notify_item_status(&item);
                return;
            }

            let dest_size = get_file_size(&item.destination);
            let src_size = if item.size > 0 {
                item.size
            } else {
                get_file_size(&item.source)
            };
            if src_size != dest_size {
                self.classify_failure(
                    &mut item,
                    ERROR_CRC.0,
                    &format!("Size mismatch: source is {} bytes, destination is {} bytes", src_size, dest_size),
                );
                self.notify_item_status(&item);
                return;
            }

            let total_hash_bytes = src_size.saturating_add(dest_size).max(1);
            let src_path = item.source.clone();
            let dst_path = item.destination.clone();
            let verify_res = self
                .hash_file_streaming(
                    &mut item,
                    &src_path,
                    options.hash_algo,
                    &file_name,
                    0,
                    total_hash_bytes,
                    true,
                    &mut streamed_bytes,
                )
                .and_then(|src_hash| {
                    let dst_hash = self.hash_file_streaming(
                        &mut item,
                        &dst_path,
                        options.hash_algo,
                        &file_name,
                        src_size,
                        total_hash_bytes,
                        false,
                        &mut streamed_bytes,
                    )?;
                    if crate::core::simd::compare_blocks_simd(&src_hash, &dst_hash).is_some() {
                        Err(ERROR_CRC.0)
                    } else {
                        Ok(src_hash)
                    }
                });

            match verify_res {
                Ok(hash) => {
                    item.verified = true;
                    if options.add_verify_info {
                        let hex_hash: String = hash.iter().map(|b| format!("{:02x}", b)).collect();
                        crate::core::fs_extra::write_verify_info(
                            &item.destination,
                            &format!("algo={};hash={}", options.hash_algo.key(), hex_hash),
                        );
                    }
                    let actual_size = item.size;
                    let rem = actual_size.saturating_sub(streamed_bytes);
                    if rem > 0 {
                        self.completed_bytes.fetch_add(rem, Ordering::SeqCst);
                    }
                    item.bytes_transferred = actual_size;
                    item.state = ItemState::Done;
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(&item);
                    self.trigger_progress(false, item.id, &file_name, actual_size, actual_size);
                }
                Err(err)
                    if self.cancel_requested.load(Ordering::SeqCst)
                        || err == ERROR_OPERATION_ABORTED.0 =>
                {
                    // Never treat cancellation as a checksum mismatch and NEVER run `at_verify_error`.
                    self.rollback_streamed_bytes(streamed_bytes);
                    item.state = ItemState::Cancelled;
                    item.error_code = ERROR_OPERATION_ABORTED.0;
                    item.error_message = "Operation cancelled".to_owned();
                    self.notify_item_status(&item);
                }
                Err(err) => {
                    self.rollback_streamed_bytes(streamed_bytes);
                    if err == ERROR_CRC.0 {
                        self.classify_failure(
                            &mut item,
                            err,
                            "Checksum mismatch: source and destination differ",
                        );
                        // Execute destructive `at_verify_error` actions ONLY on genuine checksum mismatch.
                        let destination_extended = to_extended_path(&item.destination);
                        match options.at_verify_error {
                            VerifyErrorAction::RenameErrorFile => {
                                let err_path = format!("{}.sc_verify_err", destination_extended);
                                let old_w = to_wide(&destination_extended);
                                let new_w = to_wide(&err_path);
                                let _ = unsafe {
                                    MoveFileExW(
                                        wide_ptr(&old_w),
                                        wide_ptr(&new_w),
                                        MOVEFILE_REPLACE_EXISTING,
                                    )
                                };
                            }
                            VerifyErrorAction::DeleteDestFile => {
                                let _ = self.remove_partial_destination(&destination_extended);
                            }
                            VerifyErrorAction::Timestamp1980 => {
                                set_timestamp_1980(&item.destination);
                            }
                            VerifyErrorAction::NoAction => {}
                        }
                    } else {
                        self.classify_failure(
                            &mut item,
                            err,
                            &format!(
                                "Checksum verification could not be completed: {}",
                                format_error_message(err)
                            ),
                        );
                    }
                    self.notify_item_status(&item);
                }
            }
            return;
        }

        // Cloud-Placeholder Aware Mode (OneDrive / iCloud / Dropbox online-only files):
        // check Win32 file attributes before opening the source so Skip/Fail never triggers
        // unexpected network hydration.
        if options.cloud_placeholder_policy != CloudPlaceholderPolicy::Hydrate {
            let src_attrs = get_attributes(&item.source);
            if src_attrs != INVALID_FILE_ATTRIBUTES && is_cloud_placeholder_attributes(src_attrs) {
                match options.cloud_placeholder_policy {
                    CloudPlaceholderPolicy::Skip => {
                        item.state = ItemState::Skipped;
                        item.error_message =
                            "Skipped online-only cloud placeholder without hydration".to_owned();
                        self.record_skipped_file(item.size);
                        self.notify_item_status(&item);
                        return;
                    }
                    CloudPlaceholderPolicy::Fail => {
                        self.classify_failure(
                            &mut item,
                            ERROR_NOT_SUPPORTED.0,
                            "Source is an online-only cloud placeholder (hydration disabled)",
                        );
                        self.notify_item_status(&item);
                        return;
                    }
                    CloudPlaceholderPolicy::Hydrate => {}
                }
            }
        }

        // Probe destination metadata once (`GetFileAttributesExW`) to avoid repeated SMB
        // round-trips for existence, size, timestamps and attributes across this function.
        let mut dest_meta = probe_file_attributes_ex(&item.destination);
        let mut dest_exists = dest_meta
            .as_ref()
            .map(|d| (d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0)
            .unwrap_or(false);

        // 1. Same-file check: when the destination does not exist yet, it cannot share a physical
        // file identity with the source, so only the syntactic path comparison is needed.
        let same_file = if dest_exists {
            is_same_path(&item.source, &item.destination)
        } else {
            is_same_path_syntactic(&item.source, &item.destination)
        };
        // Allow NTFS case-only Move/Rename (`foo.txt` -> `FOO.txt`) without failing as same_file.
        let is_case_only_move = (item.kind == JobKind::Move || options.transfer_mode.is_move())
            && same_file
            && {
                let norm_s = crate::core::path_utils::normalize_path(&item.source, false);
                let norm_d = crate::core::path_utils::normalize_path(&item.destination, false);
                norm_s != norm_d && norm_s.eq_ignore_ascii_case(&norm_d)
            };
        if same_file && !is_case_only_move {
            if options.modified_name_same_dir {
                let parent = get_parent_directory(&item.destination);
                item.destination = crate::core::rename::generate_unique_renamed_path(
                    &item.source,
                    &parent,
                    &options.rename_template,
                    item.size,
                );
                dest_meta = probe_file_attributes_ex(&item.destination);
                dest_exists = dest_meta
                    .as_ref()
                    .map(|d| (d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0)
                    .unwrap_or(false);
            } else {
                item.state = ItemState::Failed;
                item.error_code = ERROR_SHARING_VIOLATION.0;
                item.error_message = "Source and destination refer to the same file".to_owned();
                self.failed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                return;
            }
        }

        // Mode: Exist (Size/Date) or Exist (Newer) - Skip if destination does NOT exist!
        if !dest_exists && matches!(options.transfer_mode, TransferMode::ExistSizeDate | TransferMode::ExistNewer) {
            item.state = ItemState::Skipped;
            self.record_skipped_file(item.size);
            self.notify_item_status(&item);
            return;
        }

        // Mode-specific existence filtering when destination DOES exist:
        if dest_exists && !is_case_only_move {
            if matches!(
                options.transfer_mode,
                TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
            ) {
                item.state = ItemState::Skipped;
                self.record_skipped_file(item.size);
                self.notify_item_status(&item);
                return;
            }

            let needs_mtime_size_compare = (options.move_size_date
                && options.transfer_mode == TransferMode::MoveOverwrite)
                || matches!(
                    options.transfer_mode,
                    TransferMode::DiffSizeDate
                        | TransferMode::ExistSizeDate
                        | TransferMode::SyncSizeDate
                        | TransferMode::DiffNewer
                        | TransferMode::ExistNewer
                        | TransferMode::SyncNewer
                );

            if needs_mtime_size_compare {
                let dst_grace = options.dst_grace
                    || match options.dst_mode {
                        1 => crate::core::fs_extra::is_fat_volume(&item.destination),
                        2 => true,
                        _ => false,
                    };
                let (same_size_and_mtime, source_is_newer) = match Self::compare_file_mtime_and_size(
                    &item.source,
                    &item.destination,
                    item.size,
                    options.timestamp_tolerance_ms,
                    dst_grace,
                    dest_meta.as_ref(),
                ) {
                    Ok(pair) => pair,
                    Err(err) => {
                        // In `*Newer` modes a transient stat error must NOT be treated as "older -> Skip".
                        if matches!(
                            options.transfer_mode,
                            TransferMode::DiffNewer
                                | TransferMode::ExistNewer
                                | TransferMode::SyncNewer
                        ) {
                            self.classify_failure(
                                &mut item,
                                err,
                                &format!(
                                    "Could not read file timestamps for comparison: {}",
                                    format_error_message(err)
                                ),
                            );
                            self.notify_item_status(&item);
                            return;
                        }
                        (false, false)
                    }
                };

                if options.move_size_date
                    && options.transfer_mode == TransferMode::MoveOverwrite
                    && same_size_and_mtime
                {
                    if options.dry_run {
                        item.state = ItemState::Done;
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        return;
                    }
                    let must_verify = options.verify || options.move_verify;
                    let hashes_match = if must_verify {
                        verify_file_checksum_cancellable(
                            &item.source,
                            &item.destination,
                            options.hash_algo,
                            &self.cancel_requested,
                        )
                        .is_ok()
                    } else {
                        true
                    };
                    if self.cancel_requested.load(Ordering::SeqCst) {
                        item.state = ItemState::Cancelled;
                        item.error_code = ERROR_OPERATION_ABORTED.0;
                        item.error_message = format_error_message(ERROR_OPERATION_ABORTED.0);
                        self.notify_item_status(&item);
                        return;
                    }
                    if hashes_match {
                        let source_extended = to_extended_path(&item.source);
                        if let Err(delete_error) = secure_delete_file_cancellable(
                            &source_extended,
                            options.wipe_and_delete,
                            options.nsa_wipe,
                            Some(&self.cancel_requested),
                        ) {
                            self.classify_failure(
                                &mut item,
                                delete_error,
                                &format!(
                                    "Destination matched, but the source could not be deleted: {}",
                                    format_error_message(delete_error)
                                ),
                            );
                            self.notify_item_status(&item);
                            return;
                        }
                        if must_verify {
                            item.verified = true;
                        }
                        item.state = ItemState::Done;
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(&item);
                        return;
                    }
                }

                match options.transfer_mode {
                    TransferMode::DiffSizeDate
                    | TransferMode::ExistSizeDate
                    | TransferMode::SyncSizeDate => {
                        if same_size_and_mtime {
                            item.state = ItemState::Skipped;
                            self.record_skipped_file(item.size);
                            self.notify_item_status(&item);
                            return;
                        }
                    }
                    TransferMode::DiffNewer
                    | TransferMode::ExistNewer
                    | TransferMode::SyncNewer => {
                        if !source_is_newer {
                            item.state = ItemState::Skipped;
                            self.record_skipped_file(item.size);
                            self.notify_item_status(&item);
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }

        // 2. Conflict resolution.
        if dest_exists {
            let conflict_callback = self.lock_callbacks().conflict.clone();
            if conflict_callback.is_some() {
                self.state_machine.transition_to(EngineState::ConflictWait);
            }

            let safe_callback: Option<ConflictCallback> =
                conflict_callback.clone().map(|callback| {
                    Arc::new(move |item: &JobItem, destination: &str| {
                        // A throwing conflict callback resolves to Skip, never Overwrite (P2-3).
                        catch_unwind(AssertUnwindSafe(|| callback(item, destination)))
                            .unwrap_or(ConflictResolution::Skip)
                    }) as ConflictCallback
                });

            let effective_conflict = if options.conflict == crate::core::types::ConflictPolicy::Ask
                && conflict_callback.is_none()
                && matches!(
                    options.transfer_mode,
                    TransferMode::CopyOverwrite
                        | TransferMode::MoveOverwrite
                        | TransferMode::ExistSizeDate
                        | TransferMode::ExistNewer
                        | TransferMode::SyncSizeDate
                        | TransferMode::SyncNewer
                ) {
                crate::core::types::ConflictPolicy::Overwrite
            } else {
                options.conflict
            };

            let prev_dest = item.destination.clone();
            let resolution = resolve_conflict_ext(
                &mut item,
                effective_conflict,
                safe_callback.as_ref(),
                &options.rename_template,
            );
            if item.destination != prev_dest {
                if options.transfer_mode.is_sync() {
                    if let Ok(mut sync_guard) = self.sync_items.lock() {
                        sync_guard.push(item.clone());
                    }
                }
                dest_meta = probe_file_attributes_ex(&item.destination);
                dest_exists = dest_meta
                    .as_ref()
                    .map(|d| (d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0)
                    .unwrap_or(false);
            }

            if conflict_callback.is_some() {
                let next_state = if self.is_paused.load(Ordering::SeqCst) {
                    EngineState::Paused
                } else {
                    EngineState::Copying
                };
                self.state_machine.transition_to(next_state);
            }

            match resolution {
                ConflictResolution::Skip => {
                    item.state = ItemState::Skipped;
                    self.skipped_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(&item);
                    return;
                }
                ConflictResolution::Cancel => {
                    self.cancel();
                    item.state = ItemState::Cancelled;
                    self.notify_item_status(&item);
                    return;
                }
                _ => {}
            }
            // No ClearReadOnly here: only right before an operation that actually writes (P2-26).
        }

        if options.resume_1980
            && !options.dry_run
            && dest_exists
            && crate::core::fs_extra::is_dated_1980(&item.destination)
        {
            let dst_sz = dest_meta
                .as_ref()
                .map(|d| ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64)
                .unwrap_or_else(|| get_file_size(&item.destination));
            if dst_sz == item.size && options.verify {
                if options.verify_perfect {
                    VERIFY_MODE_COUNTERS
                        .perfect_source_rechecks
                        .fetch_add(1, Ordering::SeqCst);
                } else {
                    VERIFY_MODE_COUNTERS
                        .full_verify_fallbacks
                        .fetch_add(1, Ordering::SeqCst);
                }
                let probe = verify_file_checksum_cancellable(
                    &item.source,
                    &item.destination,
                    options.hash_algo,
                    &self.cancel_requested,
                );
                if self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_code = ERROR_OPERATION_ABORTED.0;
                    item.error_message = format_error_message(ERROR_OPERATION_ABORTED.0);
                    self.notify_item_status(&item);
                    return;
                }
                if probe.is_ok() {
                    item.verified = true;
                    if options.rate_includes_verify {
                        self.record_speed_sample(item.size);
                    }
                    if options.preserve_timestamps {
                        copy_timestamps(&item.source, &item.destination);
                    } else if options.timestamp_1980_until_verified {
                        // Clear the "unverified" 1980 marker now that verification succeeded.
                        crate::core::metadata::set_timestamp_now(&item.destination);
                    }
                    if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                        let source_extended = to_extended_path(&item.source);
                        if let Err(delete_error) = secure_delete_file_cancellable(
                            &source_extended,
                            options.wipe_and_delete,
                            options.nsa_wipe,
                            Some(&self.cancel_requested),
                        ) {
                            self.classify_failure(
                                &mut item,
                                delete_error,
                                &format!(
                                    "Verified, but the source could not be deleted: {}",
                                    format_error_message(delete_error)
                                ),
                            );
                            self.notify_item_status(&item);
                            return;
                        }
                    }
                    item.state = ItemState::Done;
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(&item);
                    return;
                }
            }
        }

        // Dry Run / Listing Mode (Simulation): zero disk mutation
        if options.dry_run {
            let actual_size = item.size;
            item.bytes_transferred = actual_size;
            item.state = ItemState::Done;
            self.completed_bytes.fetch_add(actual_size, Ordering::SeqCst);
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
            self.trigger_progress(
                false,
                item.id,
                &get_file_name(&item.source),
                actual_size,
                actual_size,
            );
            return;
        }

        if dest_exists {
            let consent = self.lock_callbacks().history.clone();
            if let Some(consent) = consent {
                use crate::platform::file_history::{identical_data, preserve_previous};
                if item.kind == JobKind::Copy && !options.transfer_mode.is_move()
                    && !options.verify && !options.preserve_ads
                    && identical_data(&item.source, &item.destination, &self.cancel_requested).unwrap_or(false)
                {
                    item.state = ItemState::Skipped;
                    self.record_skipped_file(item.size);
                    self.notify_item_status(&item);
                    return;
                }
                if !consent(&self.cancel_requested) {
                    self.cancel();
                    item.state = ItemState::Cancelled;
                    self.notify_item_status(&item);
                    return;
                }
                if let Err(reason) = preserve_previous(&item.destination, &self.cancel_requested) {
                    self.classify_failure(&mut item, ERROR_ACCESS_DENIED.0,
                        &format!("Previous version could not be saved: {reason}"));
                    self.notify_item_status(&item);
                    return;
                }
            }
            self.mark_item_overwritten(item.id);
        }

        // Ensure the target folder exists (worker-local scratch -> run-scoped RwLock cache).
        if !self.ensure_parent_dir_for_dest(&item.destination, scratch) {
            let err = last_error_code();
            self.classify_failure(
                &mut item,
                err,
                &format!(
                    "Could not create destination folder: {}",
                    format_error_message(err)
                ),
            );
            self.notify_item_status(&item);
            return;
        }

        let is_move = item.kind == JobKind::Move || options.transfer_mode.is_move();
        let is_no_overwrite = matches!(
            options.transfer_mode,
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
        );

        // Hardlink reproduction: coordinate across workers so sibling links wait until the first
        // canonical copy finishes on disk (never linking to a non-existent or half-written file,
        // and never holding the mutex across disk I/O or callbacks).
        let mut hardlink_pub: Option<HardlinkPublisher<'_>> = None;
        if options.reproduce_hardlink {
            if let Some((vol, idx, links)) = crate::core::fs_extra::file_identity(&item.source) {
                if links > 1 {
                    let key = (vol, idx);
                    let mut ready_target: Option<String> = None;
                    {
                        let mut map = self
                            .hardlink_map
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        loop {
                            if self.cancel_requested.load(Ordering::SeqCst) {
                                break;
                            }
                            match map.get(&key).cloned() {
                                Some(HardlinkState::Ready(target)) => {
                                    ready_target = Some(target);
                                    break;
                                }
                                Some(HardlinkState::InProgress) => {
                                    let (guard, _) = self
                                        .hardlink_cv
                                        .wait_timeout(map, Duration::from_millis(25))
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    map = guard;
                                }
                                Some(HardlinkState::Failed) | None => {
                                    map.insert(key, HardlinkState::InProgress);
                                    hardlink_pub = Some(HardlinkPublisher {
                                        shared: self,
                                        key,
                                        published: false,
                                    });
                                    break;
                                }
                            }
                        }
                    }
                    if self.cancel_requested.load(Ordering::SeqCst) {
                        item.state = ItemState::Cancelled;
                        item.error_code = ERROR_OPERATION_ABORTED.0;
                        item.error_message = "Operation cancelled".to_owned();
                        self.notify_item_status(&item);
                        return;
                    }
                    if let Some(target) = ready_target {
                        let staged = DestinationTransaction::new(self, &item.destination);
                        if crate::core::fs_extra::create_hard_link(&staged.path, &target)
                            && staged.commit(&item.destination, options).is_ok() {
                            if is_move {
                                let source_extended = to_extended_path(&item.source);
                                if let Err(delete_error) = secure_delete_file_cancellable(
                                    &source_extended,
                                    options.wipe_and_delete,
                                    options.nsa_wipe,
                                    Some(&self.cancel_requested),
                                ) {
                                    self.classify_failure(
                                        &mut item,
                                        delete_error,
                                        &format!(
                                            "Linked, but the source could not be deleted: {}",
                                            format_error_message(delete_error)
                                        ),
                                    );
                                    self.notify_item_status(&item);
                                    return;
                                }
                            }
                            item.state = ItemState::Done;
                            item.bytes_transferred = item.size;
                            self.completed_files.fetch_add(1, Ordering::SeqCst);
                            self.completed_bytes.fetch_add(item.size, Ordering::SeqCst);
                            self.notify_item_status(&item);
                            self.trigger_progress(
                                false,
                                item.id,
                                &get_file_name(&item.source),
                                item.size,
                                item.size,
                            );
                            return;
                        }
                    }
                }
            }
        }

        let source_extended = to_extended_path(&item.source);
        let destination_extended = to_extended_path(&item.destination);

        // 3. Move optimization: same-volume fast rename.
        if is_move && is_same_volume(&item.source, &item.destination) {
            let destination_existed = dest_exists;
            let mut destination_attributes = INVALID_FILE_ATTRIBUTES;
            if destination_existed && !is_no_overwrite {
                destination_attributes = dest_meta
                    .as_ref()
                    .map(|d| d.dwFileAttributes)
                    .unwrap_or_else(|| get_attributes(&item.destination));
                if options.force_overwrite_readonly
                    && (destination_attributes & FILE_ATTRIBUTE_READONLY.0) != 0
                {
                    let _ = set_attributes(
                        &item.destination,
                        destination_attributes & !FILE_ATTRIBUTE_READONLY.0,
                    );
                }
            }
            let move_flags = if is_no_overwrite {
                MOVE_FILE_FLAGS(0)
            } else {
                MOVEFILE_REPLACE_EXISTING
            };
            let source_wide = to_wide(&source_extended);
            let destination_wide = to_wide(&destination_extended);
            // SAFETY: both paths are NUL-terminated.
            if unsafe {
                MoveFileExW(
                    wide_ptr(&source_wide),
                    wide_ptr(&destination_wide),
                    move_flags,
                )
            }
            .is_ok()
            {
                let actual_size = if item.size > 0 {
                    item.size
                } else {
                    get_file_size(&item.destination)
                };
                if let Some(ref mut guard) = hardlink_pub {
                    guard.mark_ready(item.destination.clone());
                }
                item.bytes_transferred = actual_size;
                item.state = ItemState::Done;
                self.completed_bytes
                    .fetch_add(actual_size, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                self.trigger_progress(
                    false,
                    item.id,
                    &get_file_name(&item.source),
                    actual_size,
                    actual_size,
                );
                return;
            }
            let move_err = last_error_code();
            if is_no_overwrite
                && (move_err == ERROR_ALREADY_EXISTS.0 || move_err == ERROR_FILE_EXISTS.0)
            {
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(&item);
                return;
            }
            // Restore the old attributes before the streaming fallback (P2-37).
            if destination_existed && destination_attributes != INVALID_FILE_ATTRIBUTES {
                set_attributes(&item.destination, destination_attributes);
            }
        }

        // 3.4a. Optional `SCENC1` AES-256-GCM destination encryption.
        if let Some(ref passphrase) = options.encrypt_passphrase {
            if !passphrase.is_empty() && !options.dry_run && !is_no_overwrite {
                let staged = DestinationTransaction::new(self, &destination_extended);
                match crate::core::encryption::encrypt_file(
                    std::path::Path::new(&item.source),
                    std::path::Path::new(&staged.path),
                    passphrase,
                    crate::core::encryption::DEFAULT_PBKDF2_ITERATIONS,
                ) {
                    Ok(plain_bytes) => {
                        if let Err(code) = staged.commit(&item.destination, options) {
                            self.classify_failure(&mut item, code, &format_error_message(code));
                            self.notify_item_status(&item);
                            return;
                        }
                        if options.preserve_timestamps {
                            copy_timestamps(&item.source, &item.destination);
                        }
                        if is_move && options.serial_move {
                            let _ = secure_delete_file(&source_extended, options.wipe_and_delete, options.nsa_wipe);
                        }
                        item.bytes_transferred = plain_bytes;
                        item.state = ItemState::Done;
                        self.completed_bytes.fetch_add(plain_bytes, Ordering::SeqCst);
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.record_speed_sample(plain_bytes);
                        self.notify_item_status(&item);
                        self.trigger_progress(false, item.id, &get_file_name(&item.source), plain_bytes, item.size);
                        return;
                    }
                    Err(err_msg) => {
                        self.remove_staging_file(&staged.path);
                        self.classify_failure(&mut item, ERROR_WRITE_FAULT.0, &err_msg);
                        self.notify_item_status(&item);
                        return;
                    }
                }
            }
        }

        // 3.4b. NTFS / ReFS Sparse File Preservation (`FSCTL_QUERY_ALLOCATED_RANGES` + `FSCTL_SET_SPARSE`):
        // Copies only allocated data extents so sparse VM images / database files do not inflate to full logical size.
        if options.preserve_sparse
            && !is_move
            && !options.dry_run
            && !is_no_overwrite
            && item.size > 0
            && (get_attributes(&item.source) & FILE_ATTRIBUTE_SPARSE_FILE.0) != 0
            && !is_remote_url(&item.source)
            && !is_remote_url(&item.destination)
        {
            let staged = DestinationTransaction::new(self, &destination_extended);
            if try_copy_sparse_file(
                &source_extended,
                &staged.path,
                item.size,
                &self.cancel_requested,
            ) && staged.commit(&item.destination, options).is_ok()
            {
                if options.preserve_timestamps {
                    copy_timestamps(&item.source, &item.destination);
                }
                if options.preserve_attributes {
                    copy_attributes(&item.source, &item.destination);
                }
                if options.preserve_acl
                    && !self.volume_probe_cache.facts_for(&item.source).no_acl
                    && !self.volume_probe_cache.facts_for(&item.destination).no_acl
                {
                    copy_security_info(&item.source, &item.destination, true, options.preserve_owner);
                }
                item.bytes_transferred = item.size;
                item.state = ItemState::Done;
                self.completed_bytes.fetch_add(item.size, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.record_speed_sample(item.size);
                self.notify_item_status(&item);
                self.trigger_progress(false, item.id, &get_file_name(&item.source), item.size, item.size);
                return;
            }
        }

        // 3.4c. Rsync-style rolling delta block copy when overwriting existing local files (256 KiB ..= 64 MiB).
        if options.enable_delta_copy
            && dest_exists
            && !is_move
            && !options.dry_run
            && !is_no_overwrite
            && item.size >= 256 * 1024
            && item.size <= 64 * 1024 * 1024
            && !is_remote_url(&item.source)
            && !is_remote_url(&item.destination)
        {
            if let Ok(stats) = crate::core::delta_copy::apply_delta_copy(
                std::path::Path::new(&item.source),
                std::path::Path::new(&item.destination),
                crate::core::delta_copy::DEFAULT_DELTA_BLOCK_SIZE,
            ) {
                if options.preserve_timestamps {
                    copy_timestamps(&item.source, &item.destination);
                }
                if options.preserve_attributes {
                    copy_attributes(&item.source, &item.destination);
                }
                item.bytes_transferred = stats.total_bytes;
                item.state = ItemState::Done;
                self.completed_bytes.fetch_add(stats.total_bytes, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.record_speed_sample(stats.literal_bytes.max(1));
                self.notify_item_status(&item);
                self.trigger_progress(false, item.id, &get_file_name(&item.source), stats.total_bytes, item.size);
                return;
            }
        }

        // 3.5. ReFS / Dev Drive Copy-on-Write Block Cloning (instantaneous cluster duplication).
        if options.enable_block_cloning
            && !is_move
            && !options.dry_run
            && !options.verify
            && !is_no_overwrite
            && item.size > 0
            && self.volume_probe_cache.supports_block_cloning(&item.source)
            && self.volume_probe_cache.supports_block_cloning(&item.destination)
        {
            let staged = DestinationTransaction::new(self, &destination_extended);
            if is_same_volume(&item.source, &item.destination)
                && crate::platform::block_clone::try_block_clone_paths(&source_extended, &staged.path, item.size)
                && staged.commit(&item.destination, options).is_ok()
            {
                if options.preserve_timestamps {
                    copy_timestamps(&item.source, &item.destination);
                }
                if options.preserve_attributes {
                    copy_attributes(&item.source, &item.destination);
                }
                if options.preserve_acl && !self.volume_probe_cache.facts_for(&item.source).no_acl
                    && !self.volume_probe_cache.facts_for(&item.destination).no_acl {
                    copy_security_info(
                        &item.source,
                        &item.destination,
                        true,
                        options.preserve_owner,
                    );
                }
                if let Some(ref mut guard) = hardlink_pub {
                    guard.mark_ready(item.destination.clone());
                }
                item.bytes_transferred = item.size;
                item.state = ItemState::Done;
                self.completed_bytes.fetch_add(item.size, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.record_speed_sample(item.size);
                self.notify_item_status(&item);
                self.trigger_progress(
                    false,
                    item.id,
                    &get_file_name(&item.source),
                    item.size,
                    item.size,
                );
                return;
            }
        }

        // 3.6. SMB 2/3 Server-Side Zero-Copy (`FSCTL_SRV_COPYCHUNK_WRITE`):
        // When both source and destination are UNC paths on the same SMB/NAS server, offload the
        // copy directly inside the remote server so zero file bytes traverse the local NIC.
        if !is_move
            && !options.dry_run
            && !options.verify
            && !is_no_overwrite
            && options.speed_limit_bytes_per_sec == 0
            && item.size > 0
            && crate::platform::block_clone::same_unc_server(&item.source, &item.destination)
        {
            let file_name = get_file_name(&item.source);
            let mut last_reported = 0u64;
            let staged = DestinationTransaction::new(self, &item.destination);
            match crate::platform::block_clone::try_smb_server_side_copy(
                &item.source,
                &staged.path,
                item.size,
                &self.cancel_requested,
                |done| {
                    let delta = done.saturating_sub(last_reported);
                    last_reported = done;
                    if delta > 0 {
                        self.completed_bytes.fetch_add(delta, Ordering::SeqCst);
                        self.record_speed_sample(delta);
                        self.trigger_progress(false, item.id, &file_name, done, item.size);
                    }
                },
            ) {
                Ok(true) => {
                    if let Err(code) = staged.commit(&item.destination, options) {
                        self.completed_bytes.fetch_sub(last_reported, Ordering::SeqCst);
                        self.classify_failure(&mut item, code, &format_error_message(code));
                        self.notify_item_status(&item);
                        return;
                    }
                    if options.preserve_timestamps {
                        copy_timestamps(&item.source, &item.destination);
                    }
                    if options.preserve_attributes {
                        copy_attributes(&item.source, &item.destination);
                    }
                    if options.preserve_acl && !self.volume_probe_cache.facts_for(&item.source).no_acl
                    && !self.volume_probe_cache.facts_for(&item.destination).no_acl {
                        copy_security_info(
                            &item.source,
                            &item.destination,
                            true,
                            options.preserve_owner,
                        );
                    }
                    if let Some(ref mut guard) = hardlink_pub {
                        guard.mark_ready(item.destination.clone());
                    }
                    let remaining = item.size.saturating_sub(last_reported);
                    if remaining > 0 {
                        self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                        self.record_speed_sample(remaining);
                    }
                    item.bytes_transferred = item.size;
                    item.state = ItemState::Done;
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(&item);
                    self.trigger_progress(false, item.id, &file_name, item.size, item.size);
                    return;
                }
                Err(msg) => {
                    if last_reported > 0 {
                        self.completed_bytes
                            .fetch_sub(last_reported, Ordering::SeqCst);
                    }
                    item.state = ItemState::Cancelled;
                    item.error_message = msg;
                    self.notify_item_status(&item);
                    return;
                }
                Ok(false) => {
                    if last_reported > 0 {
                        self.completed_bytes
                            .fetch_sub(last_reported, Ordering::SeqCst);
                    }
                }
            }
        }

        // 3.7. Cross-SSD Single Huge-File Parallel Range Copy (>= 256 MiB):
        // Pre-allocates the destination once with `SetEndOfFile` and copies 2-4 aligned ranges
        // concurrently to saturate PCIe 4.0/5.0 NVMe queue depth on single huge files.
        if !is_move
            && !options.dry_run
            && !options.verify
            && !is_no_overwrite
            && options.speed_limit_bytes_per_sec == 0
            && item.size >= HUGE_FILE_PARALLEL_THRESHOLD_BYTES
        {
            let src_facts = self.volume_probe_cache.facts_for(&item.source);
            let dst_facts = self.volume_probe_cache.facts_for(&item.destination);
            let cross_ssd = !src_facts.is_cdrom && !src_facts.is_network
                && !dst_facts.is_network
                && !src_facts.is_removable
                && !dst_facts.is_removable
                && src_facts.is_rotational == Some(false)
                && dst_facts.is_rotational == Some(false)
                && !same_physical_from_facts(
                    &src_facts,
                    &dst_facts,
                    &item.source,
                    &item.destination,
                    options,
                );
            if cross_ssd {
                if let Some(completed_ok) = self.try_parallel_range_copy(
                    &mut item,
                    &source_extended,
                    &destination_extended,
                    options,
                ) {
                    if completed_ok {
                        if let Some(ref mut guard) = hardlink_pub {
                            guard.mark_ready(item.destination.clone());
                        }
                    }
                    return;
                }
            }
        }

        // 4. Small-file fast path. Direct I/O wins over it: the user explicitly asked for the
        // unbuffered path for every file at or above the threshold (which may be 0).
        // Skip staging+rename on SMB/UNC destinations where direct streaming avoids ~8 extra
        // network round-trips per small file.
        if item.size <= options.small_file_bytes as u64
            && !is_move
            && !options.verify
            && !is_no_overwrite
            && !Self::direct_io_eligible(&item, options)
            && (!self.volume_probe_cache.is_network(&item.destination)
                || (!dest_exists && !options.preserve_ads))
        {
            if self.execute_small_file_copy(
                &mut item,
                &source_extended,
                &destination_extended,
                buffer,
                dest_exists,
                dest_meta.as_ref(),
                options,
            ) {
                if item.state == ItemState::Done {
                    if let Some(ref mut guard) = hardlink_pub {
                        guard.mark_ready(item.destination.clone());
                    }
                }
                return;
            }
        }

        // 5. Streaming copy.
        // Atomic safe-overwrite staging (`DS-3`): when overwriting a pre-existing destination file,
        // write into a sibling `.supercopy_tmp` staging file and atomically swap via `MoveFileExW`
        // after copy + verify succeed so a Cancel, SMB drop, Disk-Full, or Verify error never
        // destroys the user's pre-existing destination file.
        let use_atomic_staging = dest_exists && !is_no_overwrite;
        if use_atomic_staging && crate::core::path_utils::get_available_disk_space(
            &get_parent_directory(&item.destination)).is_some_and(|(free, _)| free < item.size) {
            self.classify_failure(&mut item, ERROR_DISK_FULL.0,
                "Insufficient space for safe replacement. The original file was kept.");
            self.notify_item_status(&item);
            return;
        }
        let write_target_extended = if use_atomic_staging {
            make_staging_path(&destination_extended)
        } else {
            destination_extended.clone()
        };
        self.execute_streaming_copy(
            &mut item,
            &source_extended,
            &write_target_extended,
            buffer,
            options,
        );
        if item.state == ItemState::Done {
            if let Some(ref mut guard) = hardlink_pub {
                guard.mark_ready(item.destination.clone());
            }
        }
    }

    /// Fast direct-create (`CREATE_NEW`) path for brand-new small files when ADS preservation is
    /// not requested. Reuses the worker's buffer, writes timestamps and attributes on the open
    /// destination handle via a single `FileBasicInfo` call before closing, and marks
    /// `FileDispositionInfo` delete-on-close on any error or cancel so no partial file survives.
    fn execute_small_file_direct_create(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &mut [u8],
        allow_overwrite: bool,
        options: &CopyOptions,
    ) -> DirectSmallFileOutcome {
        let mut source_handle = match self.open_streaming_source(
            source_extended, FILE_FLAG_SEQUENTIAL_SCAN, options, None,
        ) {
            Ok(handle) => handle,
            Err(err) => {
                self.classify_failure(item, err, &format_error_message(err));
                self.notify_item_status(item);
                return DirectSmallFileOutcome::Finished;
            }
        };

        if self.cancel_requested.load(Ordering::Acquire) {
            source_handle.reset(INVALID_HANDLE_VALUE);
            self.classify_failure(
                item,
                ERROR_OPERATION_ABORTED.0,
                &format_error_message(ERROR_OPERATION_ABORTED.0),
            );
            self.notify_item_status(item);
            return DirectSmallFileOutcome::Finished;
        }

        let destination_wide = to_wide(destination_extended);
        let mut dst_flags = FILE_FLAG_SEQUENTIAL_SCAN;
        if options.write_through {
            dst_flags |= windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        }
        let creation = if allow_overwrite {
            CREATE_ALWAYS
        } else {
            CREATE_NEW
        };
        // SAFETY: `destination_wide` is NUL-terminated; `DELETE` enables atomic delete-on-close.
        let mut dest_raw = unsafe {
            CreateFileW(
                wide_ptr(&destination_wide),
                GENERIC_WRITE.0 | DELETE.0,
                FILE_SHARE_READ,
                None,
                creation,
                dst_flags,
                HANDLE(std::ptr::null_mut()),
            )
        };
        // `CREATE_ALWAYS` fails with `ERROR_ACCESS_DENIED` when overwriting an existing Read-Only
        // or Hidden file on Windows. Clear those attributes and retry once cleanly.
        if allow_overwrite && dest_raw.is_err() && last_error_code() == ERROR_ACCESS_DENIED.0 {
            let _ = unsafe {
                SetFileAttributesW(
                    wide_ptr(&destination_wide),
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                )
            };
            dest_raw = unsafe {
                CreateFileW(
                    wide_ptr(&destination_wide),
                    GENERIC_WRITE.0 | DELETE.0,
                    FILE_SHARE_READ,
                    None,
                    CREATE_ALWAYS,
                    dst_flags,
                    HANDLE(std::ptr::null_mut()),
                )
            };
        }
        let mut destination_handle = match dest_raw {
            Ok(h) if !h.is_invalid() => ScopedHandle::new(h),
            _ => {
                let err = last_error_code();
                source_handle.reset(INVALID_HANDLE_VALUE);
                if err == ERROR_FILE_EXISTS.0 || err == ERROR_ALREADY_EXISTS.0 {
                    return DirectSmallFileOutcome::DestinationAlreadyExists;
                }
                self.classify_failure(item, err, &format_error_message(err));
                self.notify_item_status(item);
                return DirectSmallFileOutcome::Finished;
            }
        };

        let mut success = true;
        let mut transfer_error = ERROR_SUCCESS.0;
        let mut total_written = 0u64;
        let mut paused_notified = false;
        let mut fallback_buf = [0u8; 4096];
        let chunk_buf: &mut [u8] = if buffer.is_empty() {
            &mut fallback_buf
        } else {
            buffer
        };

        loop {
            if self.is_paused.load(Ordering::Acquire) {
                self.wait_if_paused(item, &mut paused_notified);
            }
            if self.cancel_requested.load(Ordering::Acquire) {
                transfer_error = ERROR_OPERATION_ABORTED.0;
                success = false;
                break;
            }

            let mut bytes_read = 0u32;
            // SAFETY: `source_handle` is valid and `chunk_buf` is writable.
            let read_ok = unsafe {
                ReadFile(
                    source_handle.get(),
                    Some(chunk_buf),
                    Some(&mut bytes_read),
                    None,
                )
            }
            .is_ok();
            if !read_ok {
                transfer_error = last_error_code();
                success = false;
                break;
            }
            if bytes_read == 0 {
                break;
            }

            let mut offset = 0usize;
            let to_write = bytes_read as usize;
            while offset < to_write {
                let mut bytes_written = 0u32;
                // SAFETY: `destination_handle` is valid and `chunk_buf[offset..to_write]` is init.
                let write_ok = unsafe {
                    WriteFile(
                        destination_handle.get(),
                        Some(&chunk_buf[offset..to_write]),
                        Some(&mut bytes_written),
                        None,
                    )
                }
                .is_ok();
                if !write_ok || bytes_written == 0 {
                    transfer_error = last_error_code();
                    success = false;
                    break;
                }
                offset += bytes_written as usize;
                total_written += bytes_written as u64;
                self.rate_limiter
                    .acquire(bytes_written as u64, &self.cancel_requested);
            }
            if !success {
                break;
            }
            if item.size > 0 && total_written == item.size {
                break;
            }
        }

        if success && self.cancel_requested.load(Ordering::Acquire) {
            transfer_error = ERROR_OPERATION_ABORTED.0;
            success = false;
        }

        let (mut timestamps_applied, mut attributes_applied) = (false, false);
        if success && (options.preserve_timestamps || options.preserve_attributes) {
            let (ts_ok, attr_ok) = copy_metadata_by_handles(
                source_handle.get(),
                destination_handle.get(),
                options.preserve_timestamps,
                options.preserve_attributes,
            );
            timestamps_applied = ts_ok;
            attributes_applied = attr_ok;
        }

        let mut deleted_on_close = false;
        if !success && destination_handle.is_valid() {
            if unsafe { SetFilePointerEx(destination_handle.get(), 0, None, FILE_BEGIN) }.is_ok() {
                let _ = unsafe { SetEndOfFile(destination_handle.get()) };
            }
            let disposition = FILE_DISPOSITION_INFO {
                DeleteFile: BOOLEAN(1),
            };
            deleted_on_close = unsafe {
                SetFileInformationByHandle(
                    destination_handle.get(),
                    FileDispositionInfo,
                    &disposition as *const FILE_DISPOSITION_INFO as *const core::ffi::c_void,
                    core::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            }
            .is_ok();
        }

        source_handle.reset(INVALID_HANDLE_VALUE);
        destination_handle.reset(INVALID_HANDLE_VALUE);

        if !success {
            let removed =
                deleted_on_close || self.remove_partial_destination(destination_extended);
            self.classify_failure(item, transfer_error, &format_error_message(transfer_error));
            if !removed {
                item.error_message.push_str(&format!(
                    " [partial destination could not be removed: {destination_extended}]"
                ));
            }
            self.notify_item_status(item);
            return DirectSmallFileOutcome::Finished;
        }

        if options.preserve_timestamps && !timestamps_applied {
            copy_timestamps(&item.source, &item.destination);
        }
        if options.preserve_attributes && !attributes_applied {
            copy_attributes(&item.source, &item.destination);
        }
        if self.volume_probe_cache.facts_for(&item.source).is_cdrom {
            clear_read_only(&item.destination);
        }
        if options.preserve_acl && !self.volume_probe_cache.facts_for(&item.source).no_acl
            && !self.volume_probe_cache.facts_for(&item.destination).no_acl {
            let acl_ok = copy_security_info(
                &item.source,
                &item.destination,
                true,
                options.preserve_owner,
            );
            if !acl_ok && options.log_acl_errors {
                self.log_acl_error(&item.source, "ACL/owner copy failed");
            }
        }

        item.bytes_transferred = total_written;
        item.state = ItemState::Done;
        self.completed_bytes
            .fetch_add(total_written, Ordering::SeqCst);
        self.completed_files.fetch_add(1, Ordering::SeqCst);
        self.record_speed_sample(total_written);

        self.notify_item_status(item);
        let now_ns = self.clock_origin.elapsed().as_nanos() as i64;
        if now_ns - self.last_progress_report_ns.load(Ordering::Relaxed) >= PROGRESS_THROTTLE_NS {
            self.trigger_progress(
                false,
                item.id,
                &get_file_name(&item.source),
                total_written,
                total_written,
            );
        }
        DirectSmallFileOutcome::Finished
    }

    /// Parallel range copy for huge (>= 256 MiB) cross-SSD files.
    ///
    /// Pre-allocates the destination via `SetEndOfFile` and copies 2-4 aligned ranges concurrently
    /// to saturate PCIe 4.0/5.0 NVMe queue depth. Returns `Some(true)` on success, `Some(false)` on
    /// cancel, or `None` to fall back cleanly to the regular streaming path.
    fn try_parallel_range_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        options: &CopyOptions,
    ) -> Option<bool> {
        use std::io::{Read, Seek, SeekFrom, Write};
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;

        let workers = options.effective_workers().clamp(2, 4);
        let ranges =
            partition_huge_file_ranges(item.size, workers, HUGE_FILE_RANGE_ALIGN_BYTES);
        if ranges.len() <= 1 {
            return None;
        }
        let size_i64 = i64::try_from(item.size).ok()?;

        let mut staged = DestinationTransaction::new(self, destination_extended);
        let destination_extended = staged.path.as_str();
        // Create and pre-allocate the destination file once with contiguous NTFS extent allocation.
        {
            let dst_init = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0x0000_0001 | 0x0000_0002)
                .open(destination_extended)
                .ok()?;
            staged.owned = true;
            let handle = HANDLE(dst_init.as_raw_handle() as *mut std::ffi::c_void);
            let ok = unsafe {
                SetFilePointerEx(handle, size_i64, None, FILE_BEGIN).is_ok()
                    && SetEndOfFile(handle).is_ok()
            };
            if !ok {
                drop(dst_init);
                    return None;
            }
        }

        let file_name = get_file_name(&item.source);
        let item_id = item.id;
        let item_size = item.size;
        let copied_total = AtomicU64::new(0);
        let failed = AtomicBool::new(false);
        let cancelled = AtomicBool::new(false);

        std::thread::scope(|scope| {
            for (offset, len) in ranges {
                let src_path = source_extended;
                let dst_path = destination_extended;
                let file_name_ref = &file_name;
                let copied_ref = &copied_total;
                let failed_ref = &failed;
                let cancelled_ref = &cancelled;
                scope.spawn(move || {
                    let mut src = match std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004)
                        .open(src_path)
                    {
                        Ok(f) => f,
                        Err(_) => {
                            failed_ref.store(true, Ordering::Release);
                            return;
                        }
                    };
                    let mut dst = match std::fs::OpenOptions::new()
                        .write(true)
                        .share_mode(0x0000_0001 | 0x0000_0002)
                        .open(dst_path)
                    {
                        Ok(f) => f,
                        Err(_) => {
                            failed_ref.store(true, Ordering::Release);
                            return;
                        }
                    };
                    if src.seek(SeekFrom::Start(offset)).is_err()
                        || dst.seek(SeekFrom::Start(offset)).is_err()
                    {
                        failed_ref.store(true, Ordering::Release);
                        return;
                    }
                    let mut buf = vec![0u8; HUGE_FILE_RANGE_ALIGN_BYTES as usize];
                    let mut rem = len;
                    while rem > 0 {
                        if self.cancel_requested.load(Ordering::Relaxed) {
                            cancelled_ref.store(true, Ordering::Release);
                            return;
                        }
                        if failed_ref.load(Ordering::Acquire) {
                            return;
                        }
                        let chunk = (rem as usize).min(buf.len());
                        if src.read_exact(&mut buf[..chunk]).is_err()
                            || dst.write_all(&buf[..chunk]).is_err()
                        {
                            failed_ref.store(true, Ordering::Release);
                            return;
                        }
                        rem -= chunk as u64;
                        let done =
                            copied_ref.fetch_add(chunk as u64, Ordering::SeqCst) + chunk as u64;
                        self.completed_bytes.fetch_add(chunk as u64, Ordering::SeqCst);
                        self.record_speed_sample(chunk as u64);
                        self.trigger_progress(false, item_id, file_name_ref, done, item_size);
                    }
                });
            }
        });

        let done = copied_total.load(Ordering::Acquire);
        if cancelled.load(Ordering::Acquire) {
            if done > 0 {
                self.completed_bytes.fetch_sub(done, Ordering::SeqCst);
            }
            item.state = ItemState::Cancelled;
            item.error_message = "Operation cancelled".to_owned();
            self.notify_item_status(item);
            return Some(false);
        }
        if failed.load(Ordering::Acquire) || done != item.size {
            if done > 0 {
                self.completed_bytes.fetch_sub(done, Ordering::SeqCst);
            }
            return None;
        }

        if let Err(code) = staged.commit(&item.destination, options) {
            self.completed_bytes.fetch_sub(done, Ordering::SeqCst);
            self.classify_failure(item, code, &format_error_message(code));
            self.notify_item_status(item);
            return Some(false);
        }
        if options.preserve_timestamps {
            copy_timestamps(&item.source, &item.destination);
        }
        if options.preserve_attributes {
            copy_attributes(&item.source, &item.destination);
        }
        if options.preserve_acl && !self.volume_probe_cache.facts_for(&item.source).no_acl
                    && !self.volume_probe_cache.facts_for(&item.destination).no_acl {
            copy_security_info(&item.source, &item.destination, true, options.preserve_owner);
        }
        item.bytes_transferred = item.size;
        item.state = ItemState::Done;
        self.completed_files.fetch_add(1, Ordering::SeqCst);
        self.notify_item_status(item);
        self.trigger_progress(false, item.id, &file_name, item.size, item.size);
        Some(true)
    }

    fn execute_small_file_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &mut [u8],
        dest_exists: bool,
        _dest_meta: Option<&WIN32_FILE_ATTRIBUTE_DATA>,
        options: &CopyOptions,
    ) -> bool {
        if !options.preserve_ads {
            match self.execute_small_file_direct_create(
                item,
                source_extended,
                destination_extended,
                buffer,
                dest_exists,
                options,
            ) {
                DirectSmallFileOutcome::Finished => return true,
                DirectSmallFileOutcome::DestinationAlreadyExists => {
                    // A concurrent creator must go through conflict resolution on retry.
                    self.classify_failure(item, ERROR_FILE_EXISTS.0, &format_error_message(ERROR_FILE_EXISTS.0));
                    self.notify_item_status(item);
                    return true;
                }
            }
        }

        // Copy into a sibling staging file and only replace the destination afterwards (P1-1).
        let staged = DestinationTransaction::new(self, destination_extended);
        let cancel_flag = &self.cancel_requested as *const AtomicBool as *const core::ffi::c_void;
        let source_wide = to_wide(source_extended);
        let staging_wide = to_wide(&staged.path);
        // Always create exclusively. A sharing failure must never trigger an in-place overwrite.
        if unsafe {
            CopyFileExW(wide_ptr(&source_wide), wide_ptr(&staging_wide),
                Some(copy_progress_stub), Some(cancel_flag), None, 1)
        }.is_err() {
            let code = last_error_code();
            if code != ERROR_FILE_EXISTS.0 && code != ERROR_ALREADY_EXISTS.0 {
                self.remove_staging_file(&staged.path);
            }
            if code == ERROR_SHARING_VIOLATION.0 || code == ERROR_LOCK_VIOLATION.0 {
                return false;
            }
            self.classify_failure(item, code, &format_error_message(code));
            self.notify_item_status(item);
            return true;
        }
        if let Err(code) = staged.commit(&item.destination, options) {
            self.classify_failure(item, code, &format_error_message(code));
            self.notify_item_status(item);
            return true;
        }

        // P2-25(c) known limitation: replacing via rename does not carry destination-only
        // extended state (EFS compression/sparse/pinned attributes). Source metadata is restored.
        let src_facts = self.volume_probe_cache.facts_for(&item.source);
        let dst_facts = self.volume_probe_cache.facts_for(&item.destination);
        if options.preserve_timestamps {
            copy_timestamps(&item.source, &item.destination);
        }
        if options.preserve_attributes {
            copy_attributes(&item.source, &item.destination);
        }
        if src_facts.is_cdrom {
            clear_read_only(&item.destination);
        }
        if options.preserve_acl && !src_facts.no_acl && !dst_facts.no_acl {
            let acl_ok = copy_security_info(
                &item.source,
                &item.destination,
                true,
                options.preserve_owner,
            );
            if !acl_ok && options.log_acl_errors {
                self.log_acl_error(&item.source, "ACL/owner copy failed");
            }
        }

        let actual_size = get_file_size(&item.destination);
        item.bytes_transferred = actual_size;
        item.state = ItemState::Done;
        self.completed_bytes
            .fetch_add(actual_size, Ordering::SeqCst);
        self.completed_files.fetch_add(1, Ordering::SeqCst);
        self.record_speed_sample(actual_size);

        self.notify_item_status(item);
        self.trigger_progress(
            false,
            item.id,
            &get_file_name(&item.source),
            actual_size,
            actual_size,
        );
        true
    }

    /// Streaming entry point. When `settings.direct_io_enabled` selects a file at or above
    /// `direct_io_threshold_bytes`, the unbuffered (`FILE_FLAG_NO_BUFFERING`) path runs first; if
    /// the volume rejects unbuffered alignment, the buffered loop copies the whole item instead.
    fn execute_streaming_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &mut [u8],
        options: &CopyOptions,
    ) -> bool {
        // `overlap_io_num >= 2` selects the real OVERLAPPED pipeline; `0`/`1` keeps the historical
        // synchronous path byte-for-byte.
        let overlap = Self::effective_overlap_count(item, options);
        if overlap >= 2 {
            return self.execute_overlapped_streaming_copy(
                item,
                source_extended,
                destination_extended,
                buffer,
                options,
                overlap,
            );
        }
        if Self::direct_io_eligible(item, options) {
            match self.execute_direct_io_copy(
                item,
                source_extended,
                destination_extended,
                buffer,
                options,
            ) {
                DirectIoOutcome::Finished(result) => return result,
                DirectIoOutcome::Fallback => {
                    // State and progress were restored inside the attempt; continue buffered.
                }
            }
        }
        self.execute_buffered_streaming_copy(
            item,
            source_extended,
            destination_extended,
            buffer,
            options,
        )
    }

    /// Number of simultaneous I/O operations to keep in flight for this item.
    ///
    /// `overlap_io_num <= 1` returns 1 (synchronous path). `no_overlap_removable` forces the
    /// synchronous path when the destination volume is `DRIVE_REMOVABLE` (SD cards can misbehave
    /// with deep queues). Everything else is clamped to 32 so a hand-edited setting cannot
    /// allocate unbounded memory.
    fn effective_overlap_count(item: &JobItem, options: &CopyOptions) -> usize {
        let requested = options.overlap_io_num as usize;
        if requested <= 1 {
            return 1;
        }
        if options.no_overlap_removable
            && (destination_is_removable(&item.destination)
                || crate::core::fs_extra::is_removable_drive(&item.source))
        {
            OVERLAPPED_IO_COUNTERS
                .forced_synchronous_removable
                .fetch_add(1, Ordering::SeqCst);
            return 1;
        }
        requested.min(32)
    }

    /// `direct_io_enabled` selects the unbuffered path for files at or above the threshold.
    fn direct_io_eligible(item: &JobItem, options: &CopyOptions) -> bool {
        options.direct_io && item.size > 0 && item.size >= options.direct_io_threshold_bytes
    }

    /// Opens the source with retries for transient locks. Returns the Win32 error code on failure;
    /// alignment errors abort immediately because retrying cannot make a volume support them.
    fn open_streaming_source(
        &self,
        source_extended: &str,
        source_flags: FILE_FLAGS_AND_ATTRIBUTES,
        options: &CopyOptions,
        inject_stage: Option<DirectIoFailureStage>,
    ) -> Result<ScopedHandle, u32> {
        let mut last_error = ERROR_READ_FAULT.0;
        let max_retries = options.retry_count.max(0);
        let mut retry = 0i32;
        while retry <= max_retries {
            if self.cancel_requested.load(Ordering::SeqCst) {
                return Err(ERROR_OPERATION_ABORTED.0);
            }
            if let Some(stage) = inject_stage {
                if let Some(code) = take_injected_direct_io_failure(stage) {
                    return Err(code);
                }
            }
            let source_wide = to_wide(source_extended);
            // SAFETY: the path is NUL-terminated.
            let result = unsafe {
                CreateFileW(
                    wide_ptr(&source_wide),
                    GENERIC_READ.0,
                    FILE_SHARE_READ,
                    None,
                    OPEN_EXISTING,
                    source_flags,
                    HANDLE(std::ptr::null_mut()),
                )
            };
            match result {
                Ok(handle) => return Ok(ScopedHandle::new(handle)),
                Err(_) => {
                    last_error = last_error_code();
                    if is_direct_io_alignment_error(last_error) {
                        return Err(last_error);
                    }
                    // Progressive lock-bypass retry for files open in Excel/IDE/databases:
                    // retry with full share mode + FILE_FLAG_BACKUP_SEMANTICS before sleeping.
                    if crate::platform::vss::is_locked_file_error(last_error) {
                        let shared_res = unsafe {
                            CreateFileW(
                                wide_ptr(&source_wide),
                                GENERIC_READ.0,
                                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                                None,
                                OPEN_EXISTING,
                                source_flags | windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
                                HANDLE(std::ptr::null_mut()),
                            )
                        };
                        if let Ok(handle) = shared_res {
                            return Ok(ScopedHandle::new(handle));
                        }
                    }
                    if retry < max_retries
                        && crate::core::retry_policy::is_transient_error(Some(last_error), "")
                    {
                        let mut remaining_ms = crate::core::retry_policy::backoff_delay_ms(
                            retry as u32,
                            options.retry_delay_ms.max(200),
                        );
                        while remaining_ms > 0 {
                            if self.cancel_requested.load(Ordering::SeqCst) {
                                return Err(ERROR_OPERATION_ABORTED.0);
                            }
                            let slice = remaining_ms.min(25);
                            unsafe { Sleep(slice) };
                            remaining_ms -= slice;
                        }
                    } else if !crate::core::retry_policy::is_transient_error(Some(last_error), "") {
                        return Err(last_error);
                    }
                }
            }
            retry += 1;
        }
        Err(last_error)
    }

    /// Opens the destination in place for streaming, clearing a read-only attribute right before
    /// the write and restoring it again if the open fails (P2-26/P2-37).
    fn open_streaming_destination(
        &self,
        item: &mut JobItem,
        destination_extended: &str,
        destination_flags: FILE_FLAGS_AND_ATTRIBUTES,
        options: &CopyOptions,
        inject_stage: Option<DirectIoFailureStage>,
    ) -> Result<ScopedHandle, u32> {
        if let Some(code) = inject_stage.and_then(take_injected_direct_io_failure) {
            return Err(code);
        }

        let share_mode = if options.shared_open_dest {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_MODE(0)
        };
        let creation_disposition = if destination_extended != to_extended_path(&item.destination) || matches!(
            options.transfer_mode,
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
        ) {
            CREATE_NEW
        } else {
            CREATE_ALWAYS
        };
        let destination_wide = to_wide(destination_extended);
        let try_create = |access: u32| -> Result<ScopedHandle, u32> {
            // SAFETY: the path is NUL-terminated.
            let created = unsafe {
                CreateFileW(
                    wide_ptr(&destination_wide),
                    access,
                    share_mode,
                    None,
                    creation_disposition,
                    destination_flags,
                    HANDLE(std::ptr::null_mut()),
                )
            };
            created.map(ScopedHandle::new).map_err(|_| last_error_code())
        };

        // Request `DELETE` access alongside `GENERIC_WRITE` so a cancelled/failed transfer can
        // mark the partial file delete-on-close (`FileDispositionInfo`) before `CloseHandle`
        // without an extra SMB `DeleteFileW` round-trip.
        let second_error = match try_create(GENERIC_WRITE.0 | DELETE.0) {
            Ok(handle) => return Ok(handle),
            Err(error) if error == ERROR_ACCESS_DENIED.0 || error == ERROR_INVALID_PARAMETER.0 => {
                match try_create(GENERIC_WRITE.0) {
                    Ok(handle) => return Ok(handle),
                    Err(err) => err,
                }
            }
            Err(error) => return Err(error),
        };

        if second_error != ERROR_ACCESS_DENIED.0 || destination_extended != to_extended_path(&item.destination) {
            return Err(second_error);
        }

        // Only probe and clear read-only when `CreateFileW` actually failed with access denied.
        let mut destination_attributes = INVALID_FILE_ATTRIBUTES;
        if options.force_overwrite_readonly {
            let attrs = get_attributes(&item.destination);
            if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
                destination_attributes = attrs;
                let _ = set_attributes(&item.destination, attrs & !FILE_ATTRIBUTE_READONLY.0);
            }
        }
        if destination_attributes == INVALID_FILE_ATTRIBUTES {
            return Err(second_error);
        }

        match try_create(GENERIC_WRITE.0 | DELETE.0).or_else(|_| try_create(GENERIC_WRITE.0)) {
            Ok(handle) => Ok(handle),
            Err(error) => {
                set_attributes(&item.destination, destination_attributes);
                Err(error)
            }
        }
    }

    /// Pre-allocates when the snapshot size is known and enabled; on a non-disk-full failure
    /// continues without pre-allocation instead of leaving the pointer at EOF (P2-1). Returns
    /// `false` when the item was already classified as failed.
    fn preallocate_destination_space(
        &self,
        item: &mut JobItem,
        destination_extended: &str,
        destination_handle: &mut ScopedHandle,
        preallocate_bytes: u64,
        options: &CopyOptions,
    ) -> bool {
        if !options.preallocate_space || preallocate_bytes == 0 {
            return true;
        }
        let preallocated = unsafe {
            SetFilePointerEx(
                destination_handle.get(),
                preallocate_bytes as i64,
                None,
                FILE_BEGIN,
            )
        }
        .is_ok()
            && unsafe { SetEndOfFile(destination_handle.get()) }.is_ok();
        if !preallocated {
            let error = last_error_code();
            if error == ERROR_DISK_FULL.0 {
                destination_handle.reset(INVALID_HANDLE_VALUE);
                let destination_removed = self.remove_partial_destination(destination_extended);
                self.classify_failure(item, error, "Disk is full");
                if !destination_removed {
                    item.error_message.push_str(&format!(
                        " [partial destination could not be removed: {destination_extended}]"
                    ));
                }
                self.notify_item_status(item);
                return false;
            }
        }
        // The data must always be written from offset 0.
        if unsafe { SetFilePointerEx(destination_handle.get(), 0, None, FILE_BEGIN) }.is_err() {
            let error = last_error_code();
            destination_handle.reset(INVALID_HANDLE_VALUE);
            let destination_removed = self.remove_partial_destination(destination_extended);
            self.classify_failure(item, error, &format_error_message(error));
            if !destination_removed {
                item.error_message.push_str(&format!(
                    " [partial destination could not be removed: {destination_extended}]"
                ));
            }
            self.notify_item_status(item);
            return false;
        }
        true
    }

    /// Buffered streaming copy (the behaviour before Direct I/O existed).
    fn execute_buffered_streaming_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &mut [u8],
        options: &CopyOptions,
    ) -> bool {
        let mut _vss_guard: Option<Arc<crate::platform::vss::VssSnapshotGuard>> = None;
        let mut source_handle = match self.open_streaming_source(
            source_extended,
            FILE_FLAG_SEQUENTIAL_SCAN,
            options,
            None,
        ) {
            Ok(handle) => handle,
            Err(error) if crate::platform::vss::is_locked_file_error(error) => {
                // Tier 3 locked-file bypass: job-scoped Volume Shadow Copy snapshot (when elevated).
                let vss_opened = self
                    .vss_manager
                    .resolve_shadow_path(std::path::Path::new(&item.source))
                    .and_then(|(guard, shadow)| {
                    let shadow_w = to_wide(&shadow.to_string_lossy());
                    let handle = unsafe {
                        CreateFileW(
                            wide_ptr(&shadow_w),
                            GENERIC_READ.0,
                            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                            None,
                            OPEN_EXISTING,
                            FILE_FLAG_SEQUENTIAL_SCAN,
                            HANDLE(std::ptr::null_mut()),
                        )
                    }
                    .map_err(|e| format!("open shadow failed: {e}"))?;
                    Ok((guard, ScopedHandle::new(handle)))
                });
                match vss_opened {
                    Ok((guard, handle)) => {
                        _vss_guard = Some(guard);
                        handle
                    }
                    Err(_) => {
                        self.classify_failure(item, error, &format_error_message(error));
                        self.notify_item_status(item);
                        return false;
                    }
                }
            }
            Err(error) => {
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return false;
            }
        };

        let mut destination_flags = FILE_FLAG_SEQUENTIAL_SCAN;
        if options.write_through {
            destination_flags |= windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        }
        let mut destination_handle = match self.open_streaming_destination(
            item,
            destination_extended,
            destination_flags,
            options,
            None,
        ) {
            Ok(handle) => handle,
            Err(error)
                if matches!(
                    options.transfer_mode,
                    TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
                ) && (error == ERROR_FILE_EXISTS.0 || error == ERROR_ALREADY_EXISTS.0) =>
            {
                source_handle.reset(INVALID_HANDLE_VALUE);
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return false;
            }
            Err(error) => {
                source_handle.reset(INVALID_HANDLE_VALUE);
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return false;
            }
        };

        if !self.preallocate_destination_space(
            item,
            destination_extended,
            &mut destination_handle,
            item.size,
            options,
        ) {
            source_handle.reset(INVALID_HANDLE_VALUE);
            return false;
        }

        let mut success = true;
        let mut transfer_error = 0u32;
        let mut paused_notified = false;
        let mut bytes_copied = 0u64;
        // Non-perfect verify hashes the source while copying; perfect verify re-reads it later.
        let mut streamed_hasher = if options.verify && !options.verify_perfect {
            Some(crate::core::hash::StreamHasher::new(options.hash_algo))
        } else {
            None
        };

        loop {
            self.wait_if_paused(item, &mut paused_notified);
            if self.cancel_requested.load(Ordering::SeqCst) {
                success = false;
                break;
            }

            let mut bytes_read = 0u32;
            // SAFETY: the source handle is valid and `buffer` is a valid mutable slice.
            let read_result = unsafe {
                ReadFile(
                    source_handle.get(),
                    Some(buffer),
                    Some(&mut bytes_read),
                    None,
                )
            };
            if read_result.is_err() {
                transfer_error = last_error_code();
                success = false;
                break;
            }
            if bytes_read == 0 {
                break; // EOF
            }
            if let Some(hasher) = streamed_hasher.as_mut() {
                hasher.update(&buffer[..bytes_read as usize]);
            }

            let mut bytes_written = 0u32;
            // SAFETY: the destination handle is valid and the source bytes are initialized.
            let write_result = unsafe {
                WriteFile(
                    destination_handle.get(),
                    Some(&buffer[..bytes_read as usize]),
                    Some(&mut bytes_written),
                    None,
                )
            };
            if write_result.is_err() || bytes_written != bytes_read {
                transfer_error = last_error_code();
                success = false;
                break;
            }

            bytes_copied += bytes_written as u64;
            item.bytes_transferred += bytes_written as u64;
            self.completed_bytes
                .fetch_add(bytes_written as u64, Ordering::SeqCst);
            self.record_speed_sample(bytes_written as u64);
            self.trigger_progress(
                false,
                item.id,
                &get_file_name(&item.source),
                item.bytes_transferred,
                item.size,
            );

            self.maybe_cancel_after_first_chunk(item.id);

            self.rate_limiter
                .acquire(bytes_written as u64, &self.cancel_requested);

            // Deterministic test barrier: after the first chunk (unconditional, unlike the
            // 50 ms-throttled progress callback) so pause/cancel tests never race completion.
            #[cfg(test)]
            self.run_test_barriers();
        }

        if success {
            if let Some(hasher) = streamed_hasher {
                if let Ok(mut hashes) = self.streamed_hashes.lock() {
                    hashes.insert(item.id, hasher.finish());
                    VERIFY_MODE_COUNTERS
                        .source_hashes_recorded
                        .fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        self.finish_streaming_transfer(
            item,
            source_extended,
            destination_extended,
            options,
            bytes_copied,
            success,
            transfer_error,
            &mut source_handle,
            &mut destination_handle,
        )
    }

    /// Shared tail for the buffered and unbuffered streaming loops.
    ///
    /// Truncates the destination to the copied byte count (the unbuffered path zero-pads the final
    /// partial sector, so this is what restores the exact source length), then keeps the existing
    /// failure classification, verification, metadata and Move behaviour (P0-3, P2-7, P2-38/P2-43).
    fn finish_streaming_transfer(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        options: &CopyOptions,
        bytes_copied: u64,
        mut success: bool,
        mut transfer_error: u32,
        source_handle: &mut ScopedHandle,
        destination_handle: &mut ScopedHandle,
    ) -> bool {
        // Truncate to the bytes actually written when pre-allocation set a larger initial EOF
        // and the source shrank while copying (P0-3). On normal buffered `CREATE_ALWAYS` writes
        // without pre-allocation, EOF is already at `bytes_transferred`, so skipping the redundant
        // `SetEndOfFile` avoids an extra synchronous `SMB2_SET_INFO` round-trip per file.
        if success
            && destination_handle.is_valid()
            && options.preallocate_space
            && item.bytes_transferred != item.size
        {
            let final_size = item.bytes_transferred as i64;
            let truncated =
                unsafe { SetFilePointerEx(destination_handle.get(), final_size, None, FILE_BEGIN) }
                    .is_ok()
                    && unsafe { SetEndOfFile(destination_handle.get()) }.is_ok();
            if !truncated {
                transfer_error = last_error_code();
                success = false;
            }
        }

        let is_move = item.kind == JobKind::Move || options.transfer_mode.is_move();
        let final_dest_extended = to_extended_path(&item.destination);
        let is_staged_overwrite = destination_extended != final_dest_extended;
        let effective_verify = options.verify || (is_move && options.move_verify);

        // Fast handle-based metadata preservation before closing the source and destination
        // handles: avoids 4 extra `CreateFileW`/`CloseHandle`/`SetFileAttributesW` round-trips per
        // file over SMB when neither verification nor alternate streams will touch the file after
        // close.
        let (mut timestamps_applied, mut attributes_applied) = (false, false);
        if success
            && !effective_verify
            && !options.preserve_ads
            && source_handle.is_valid()
            && destination_handle.is_valid()
            && (options.preserve_timestamps || options.preserve_attributes)
        {
            let (ts_ok, attr_ok) = copy_metadata_by_handles(
                source_handle.get(),
                destination_handle.get(),
                options.preserve_timestamps,
                options.preserve_attributes,
            );
            timestamps_applied = ts_ok;
            attributes_applied = attr_ok;
        }

        // On cancel or failure, truncate the open destination handle to 0 bytes and mark it
        // delete-on-close before `CloseHandle`. Over SMB (`mrxsmb`), `SetEndOfFile(0)` purges dirty
        // cache pages in RAM (`CcPurgeCacheSection`) so `CloseHandle` returns immediately instead
        // of flushing megabytes of partial data over the slow network before `DeleteFileW`.
        let mut deleted_on_close = false;
        if !success && destination_handle.is_valid() {
            if unsafe { SetFilePointerEx(destination_handle.get(), 0, None, FILE_BEGIN) }.is_ok() {
                let _ = unsafe { SetEndOfFile(destination_handle.get()) };
            }
            let disposition = FILE_DISPOSITION_INFO {
                DeleteFile: BOOLEAN(1),
            };
            deleted_on_close = unsafe {
                SetFileInformationByHandle(
                    destination_handle.get(),
                    FileDispositionInfo,
                    &disposition as *const FILE_DISPOSITION_INFO as *const core::ffi::c_void,
                    core::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            }
            .is_ok();
        }

        // Close handles before fallback metadata or deletion.
        source_handle.reset(INVALID_HANDLE_VALUE);
        destination_handle.reset(INVALID_HANDLE_VALUE);

        if !success {
            // Bytes written into a partial file that is about to be deleted must not count (P2-7).
            if bytes_copied > 0 {
                self.completed_bytes
                    .fetch_sub(bytes_copied, Ordering::SeqCst);
            }
            let destination_removed =
                deleted_on_close || self.remove_partial_destination(destination_extended);
            self.classify_failure(item, transfer_error, &format_error_message(transfer_error));
            if !destination_removed {
                item.error_message.push_str(&format!(
                    " [partial destination could not be removed: {destination_extended}]"
                ));
            }
            self.notify_item_status(item);
            return false;
        }

        // Verification (P2-38/P2-43). When using atomic overwrite staging, verify the staging file
        // BEFORE replacing the pre-existing destination so a mismatch leaves the old file intact!
        let written_plain_path = strip_extended_prefix(destination_extended);
        if effective_verify {
            let source_path = item.source.clone();
            if options.timestamp_1980_until_verified && !is_staged_overwrite {
                set_timestamp_1980(&written_plain_path);
            }
            if !self.verify_copied_file(
                item,
                &source_path,
                &written_plain_path,
                options.hash_algo,
                options.rate_includes_verify,
                options.verify_perfect,
            ) {
                if bytes_copied > 0 {
                    self.completed_bytes
                        .fetch_sub(bytes_copied, Ordering::SeqCst);
                }
                if is_staged_overwrite || self.cancel_requested.load(Ordering::SeqCst) {
                    // Always clean up only the staging / cancelled partial file; never touch the
                    // pre-existing destination on a staged overwrite failure or cancellation!
                    let _ = self.remove_partial_destination(destination_extended);
                } else if item.error_code == ERROR_CRC.0 {
                    // Run `at_verify_error` ONLY on genuine checksum mismatch (never read errors).
                    match options.at_verify_error {
                        VerifyErrorAction::RenameErrorFile => {
                            let err_path = format!("{}.sc_verify_err", destination_extended);
                            let old_w = to_wide(destination_extended);
                            let new_w = to_wide(&err_path);
                            let _ = unsafe {
                                MoveFileExW(
                                    wide_ptr(&old_w),
                                    wide_ptr(&new_w),
                                    MOVEFILE_REPLACE_EXISTING,
                                )
                            };
                        }
                        VerifyErrorAction::DeleteDestFile => {
                            let destination_removed =
                                self.remove_partial_destination(destination_extended);
                            if !destination_removed {
                                item.error_message.push_str(&format!(
                                    " [partial destination could not be removed: {destination_extended}]"
                                ));
                            }
                        }
                        VerifyErrorAction::Timestamp1980 => {
                            set_timestamp_1980(&written_plain_path);
                        }
                        VerifyErrorAction::NoAction => {}
                    }
                }
                self.notify_item_status(item);
                return false;
            }
        }

        // Commit atomic staging file over pre-existing destination after copy + verify succeeded.
        if is_staged_overwrite {
            if self.cancel_requested.load(Ordering::SeqCst) {
                if bytes_copied > 0 {
                    self.completed_bytes
                        .fetch_sub(bytes_copied, Ordering::SeqCst);
                }
                let _ = self.remove_staging_file(destination_extended);
                self.classify_failure(
                    item,
                    ERROR_OPERATION_ABORTED.0,
                    &format_error_message(ERROR_OPERATION_ABORTED.0),
                );
                self.notify_item_status(item);
                return false;
            }
            if let Err(commit_err) = self.commit_staged_download(
                destination_extended,
                &item.destination,
                options.force_overwrite_readonly,
            ) {
                if bytes_copied > 0 {
                    self.completed_bytes
                        .fetch_sub(bytes_copied, Ordering::SeqCst);
                }
                let _ = self.remove_staging_file(destination_extended);
                self.classify_failure(item, commit_err, &format_error_message(commit_err));
                self.notify_item_status(item);
                return false;
            }
        }

        if effective_verify {
            if options.add_verify_info {
                let cached = self
                    .last_verified_hashes
                    .lock()
                    .ok()
                    .and_then(|mut map| map.remove(&item.id));
                let hash_opt = cached.or_else(|| {
                    hash_file_cancellable(&item.destination, options.hash_algo, &self.cancel_requested).ok()
                });
                if let Some(hash) = hash_opt {
                    let hex_hash: String = hash.iter().map(|b| format!("{:02x}", b)).collect();
                    crate::core::fs_extra::write_verify_info(
                        &item.destination,
                        &format!("algo={};hash={}", options.hash_algo.key(), hex_hash),
                    );
                }
            }
            // The 1980 marker means "not verified yet": a successful verification must clear it.
            // Time preservation below restores the real source times; without it the marker is
            // replaced by the current time so a later `resume_1980` run cannot mistake a verified
            // file for an unfinished one.
            if options.timestamp_1980_until_verified && !options.preserve_timestamps {
                crate::core::metadata::set_timestamp_now(&item.destination);
            }
        }

        // Copy alternate data streams BEFORE restoring timestamps and read-only attributes so
        // writing a stream neither fails with ACCESS_DENIED nor clobbers the preserved mtime.
        let src_facts = self.volume_probe_cache.facts_for(&item.source);
        let dst_facts = self.volume_probe_cache.facts_for(&item.destination);
        if options.preserve_ads && !src_facts.no_ads && !dst_facts.no_ads {
            if let Err(error) = crate::core::fs_extra::copy_alternate_streams(&item.source, &item.destination) {
                if options.log_ads_errors {
                    self.log_ads_error(
                        &item.source,
                        &format!("alternate-stream copy failed (code {error})"),
                    );
                }
            }
        }

        // Metadata preservation (fallback when not already applied on the open handles).
        if options.preserve_timestamps && !timestamps_applied {
            copy_timestamps(&item.source, &item.destination);
        }
        if options.preserve_attributes && !attributes_applied {
            copy_attributes(&item.source, &item.destination);
        }
        if src_facts.is_cdrom {
            clear_read_only(&item.destination);
        }
        if options.preserve_acl && !src_facts.no_acl && !dst_facts.no_acl {
            let acl_ok = copy_security_info(
                &item.source,
                &item.destination,
                true,
                options.preserve_owner,
            );
            if !acl_ok && options.log_acl_errors {
                self.log_acl_error(&item.source, "ACL/owner copy failed");
            }
        }

        // Cross-volume / fallback Move: never delete the source if cancellation was requested.
        if is_move {
            if self.cancel_requested.load(Ordering::SeqCst) {
                if bytes_copied > 0 {
                    self.completed_bytes
                        .fetch_sub(bytes_copied, Ordering::SeqCst);
                }
                if !is_staged_overwrite {
                    let _ = self.remove_partial_destination(&final_dest_extended);
                }
                self.classify_failure(
                    item,
                    ERROR_OPERATION_ABORTED.0,
                    &format_error_message(ERROR_OPERATION_ABORTED.0),
                );
                self.notify_item_status(item);
                return false;
            }
            let delete_res = secure_delete_file_cancellable(
                source_extended,
                options.wipe_and_delete,
                options.nsa_wipe,
                Some(&self.cancel_requested),
            );
            if let Err(delete_error) = delete_res {
                self.classify_failure(
                    item,
                    delete_error,
                    &format!(
                        "Copied, but the source could not be deleted: {}",
                        format_error_message(delete_error)
                    ),
                );
                self.notify_item_status(item);
                return false;
            }
            if options.serial_move {
                let parent = get_parent_directory(&item.source);
                if !parent.is_empty() && is_directory_empty(&parent) {
                    let parent_key = canonical_path_key(&parent);
                    let in_job = {
                        let moves = self
                            .directory_moves
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        moves
                            .iter()
                            .any(|d| canonical_path_key(&d.source) == parent_key)
                    };
                    if in_job {
                        let parent_ext = to_extended_path(&parent);
                        let parent_w = to_wide(&parent_ext);
                        if unsafe { RemoveDirectoryW(wide_ptr(&parent_w)) }.is_ok() {
                            let mut moves = self
                                .directory_moves
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            moves.retain(|d| canonical_path_key(&d.source) != parent_key);
                        }
                    }
                }
            }
        }

        item.state = ItemState::Done;
        self.completed_files.fetch_add(1, Ordering::SeqCst);
        self.notify_item_status(item);
        self.trigger_progress(
            false,
            item.id,
            &get_file_name(&item.source),
            item.bytes_transferred,
            item.size,
        );
        true
    }

    /// Unbuffered (`FILE_FLAG_NO_BUFFERING`) copy of one item.
    ///
    /// Buffers, file offsets and transfer lengths are aligned to the larger of the two volume
    /// sector sizes (queried with `GetVolumePathNameW` + `GetDiskFreeSpaceW`, never assumed). The
    /// final partial sector is zero-padded on write and the shared tail truncates the destination
    /// back to the exact source length. Any alignment error during open/read/write removes the
    /// partial destination and returns [`DirectIoOutcome::Fallback`] (the buffered loop then copies
    /// the whole item); every other error behaves exactly like the buffered path.
    fn execute_direct_io_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &[u8],
        options: &CopyOptions,
    ) -> DirectIoOutcome {
        let source_sector_bytes = volume_sector_size_for_path(source_extended);
        let destination_sector_bytes = volume_sector_size_for_path(destination_extended);
        DIRECT_IO_COUNTERS.attempts.fetch_add(1, Ordering::SeqCst);
        let Some(plan) = plan_direct_io(
            buffer.len(),
            item.size,
            source_sector_bytes,
            destination_sector_bytes,
        ) else {
            // Unusable sector size: stay honest and keep the buffered path.
            self.record_direct_io_fallback(ERROR_NOT_SUPPORTED.0);
            return DirectIoOutcome::Fallback;
        };
        DIRECT_IO_COUNTERS
            .source_sector_bytes
            .store(plan.source_sector_bytes, Ordering::SeqCst);
        DIRECT_IO_COUNTERS
            .destination_sector_bytes
            .store(plan.destination_sector_bytes, Ordering::SeqCst);
        DIRECT_IO_COUNTERS
            .alignment_bytes
            .store(plan.alignment as u32, Ordering::SeqCst);

        let source_flags = FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_NO_BUFFERING;
        DIRECT_IO_COUNTERS
            .source_flags
            .store(source_flags.0, Ordering::SeqCst);
        let mut source_handle = match self.open_streaming_source(
            source_extended,
            source_flags,
            options,
            Some(DirectIoFailureStage::SourceOpen),
        ) {
            Ok(handle) => handle,
            Err(error) => {
                if is_direct_io_alignment_error(error) {
                    self.record_direct_io_fallback(error);
                    return DirectIoOutcome::Fallback;
                }
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return DirectIoOutcome::Finished(false);
            }
        };

        // Use the real file size instead of the scan snapshot so a file that changed size is still
        // copied completely (the buffered loop reads until EOF).
        let mut file_size = 0i64;
        // SAFETY: the source handle is valid and `file_size` is a valid out-pointer.
        let actual_size = if unsafe { GetFileSizeEx(source_handle.get(), &mut file_size) }.is_ok()
            && file_size > 0
        {
            file_size as u64
        } else {
            source_handle.reset(INVALID_HANDLE_VALUE);
            self.record_direct_io_fallback(ERROR_NOT_SUPPORTED.0);
            return DirectIoOutcome::Fallback;
        };

        let mut destination_flags = FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_NO_BUFFERING;
        if options.write_through {
            destination_flags |= windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        }
        DIRECT_IO_COUNTERS
            .destination_flags
            .store(destination_flags.0, Ordering::SeqCst);
        let mut destination_handle = match self.open_streaming_destination(
            item,
            destination_extended,
            destination_flags,
            options,
            Some(DirectIoFailureStage::DestinationOpen),
        ) {
            Ok(handle) => handle,
            Err(error) => {
                source_handle.reset(INVALID_HANDLE_VALUE);
                if is_direct_io_alignment_error(error) {
                    self.record_direct_io_fallback(error);
                    return DirectIoOutcome::Fallback;
                }
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return DirectIoOutcome::Finished(false);
            }
        };

        // Unbuffered handles reject an unaligned length, so pre-allocate the sector-rounded size.
        let preallocate_bytes =
            align_up_u64(item.size, plan.alignment as u64).unwrap_or(item.size);
        if !self.preallocate_destination_space(
            item,
            destination_extended,
            &mut destination_handle,
            preallocate_bytes,
            options,
        ) {
            source_handle.reset(INVALID_HANDLE_VALUE);
            return DirectIoOutcome::Finished(false);
        }

        // The worker buffer was allocated for buffered I/O and is not guaranteed to be
        // sector-aligned. Reserve `alignment` extra bytes and use the aligned window inside it.
        let alignment = plan.alignment;
        let chunk_bytes = plan.chunk_bytes;
        let mut raw_buffer = vec![0u8; chunk_bytes + alignment];
        let alignment_offset = {
            let base = raw_buffer.as_ptr() as usize;
            (alignment - (base % alignment)) % alignment
        };
        let aligned = &mut raw_buffer[alignment_offset..alignment_offset + chunk_bytes];

        let mut success = true;
        let mut transfer_error = 0u32;
        let mut paused_notified = false;
        let mut bytes_copied = 0u64;
        let mut offset = 0u64;
        let mut iteration = 0u64;
        // Non-perfect verify hashes the source while copying (perfect verify re-reads it later).
        let mut streamed_hasher = if options.verify && !options.verify_perfect {
            Some(crate::core::hash::StreamHasher::new(options.hash_algo))
        } else {
            None
        };

        loop {
            self.wait_if_paused(item, &mut paused_notified);
            if self.cancel_requested.load(Ordering::SeqCst) {
                success = false;
                break;
            }

            let remaining = actual_size.saturating_sub(offset);
            if remaining == 0 {
                break;
            }
            // Never read past the end by more than the final (partial) sector.
            let request = if remaining < chunk_bytes as u64 {
                let Some(rounded) = align_up_u64(remaining, alignment as u64) else {
                    transfer_error = ERROR_INVALID_PARAMETER.0;
                    success = false;
                    break;
                };
                rounded.min(chunk_bytes as u64) as usize
            } else {
                chunk_bytes
            };

            let read_stage = if iteration == 0 {
                DirectIoFailureStage::FirstRead
            } else {
                DirectIoFailureStage::SecondRead
            };
            let mut bytes_read = 0u32;
            let read_error = if let Some(code) = take_injected_direct_io_failure(read_stage) {
                Some(code)
            } else if unsafe {
                SetFilePointerEx(source_handle.get(), offset as i64, None, FILE_BEGIN)
            }
            .is_err()
            {
                Some(last_error_code())
            } else if unsafe {
                ReadFile(
                    source_handle.get(),
                    Some(&mut aligned[..request]),
                    Some(&mut bytes_read),
                    None,
                )
            }
            .is_err()
            {
                Some(last_error_code())
            } else {
                None
            };
            if let Some(code) = read_error {
                transfer_error = code;
                success = false;
                break;
            }
            if bytes_read == 0 {
                break;
            }

            // Unbuffered reads may return a short/zero-padded tail; only real file bytes count as
            // progress, and the padding written below is never added to the byte counters.
            let actual = (bytes_read as u64).min(remaining) as usize;
            if actual == 0 {
                break;
            }
            let Some(padded_bytes) = align_up_usize(actual, alignment) else {
                transfer_error = ERROR_INVALID_PARAMETER.0;
                success = false;
                break;
            };
            if let Some(hasher) = streamed_hasher.as_mut() {
                hasher.update(&aligned[..actual]);
            }
            aligned[actual..padded_bytes].fill(0);
            if (aligned.as_ptr() as usize) % alignment != 0
                || offset % alignment as u64 != 0
                || padded_bytes % alignment != 0
            {
                DIRECT_IO_COUNTERS
                    .misaligned_operations
                    .fetch_add(1, Ordering::SeqCst);
            }

            let write_stage = if iteration == 0 {
                DirectIoFailureStage::FirstWrite
            } else {
                DirectIoFailureStage::SecondWrite
            };
            let mut bytes_written = 0u32;
            let write_error = if let Some(code) = take_injected_direct_io_failure(write_stage) {
                Some(code)
            } else if unsafe {
                SetFilePointerEx(destination_handle.get(), offset as i64, None, FILE_BEGIN)
            }
            .is_err()
            {
                Some(last_error_code())
            } else if unsafe {
                WriteFile(
                    destination_handle.get(),
                    Some(&aligned[..padded_bytes]),
                    Some(&mut bytes_written),
                    None,
                )
            }
            .is_err()
                || bytes_written as usize != padded_bytes
            {
                Some(last_error_code())
            } else {
                None
            };
            if let Some(code) = write_error {
                transfer_error = code;
                success = false;
                break;
            }
            DIRECT_IO_COUNTERS
                .padding_bytes
                .fetch_add((padded_bytes - actual) as u64, Ordering::SeqCst);

            bytes_copied += actual as u64;
            item.bytes_transferred += actual as u64;
            self.completed_bytes.fetch_add(actual as u64, Ordering::SeqCst);
            self.record_speed_sample(actual as u64);
            self.trigger_progress(
                false,
                item.id,
                &get_file_name(&item.source),
                item.bytes_transferred,
                item.size,
            );

            self.maybe_cancel_after_first_chunk(item.id);

            self.rate_limiter
                .acquire(actual as u64, &self.cancel_requested);

            // Deterministic test barrier (same placement as the buffered loop).
            #[cfg(test)]
            self.run_test_barriers();

            offset += actual as u64;
            iteration += 1;
            if self.cancel_requested.load(Ordering::SeqCst) {
                success = false;
                transfer_error = ERROR_OPERATION_ABORTED.0;
                break;
            }
            if actual as u64 == remaining {
                // Reached the final sector (or a source that shrank): nothing can follow.
                break;
            }
            if (bytes_read as usize) < request {
                // A short read with file data still expected cannot be continued from an unaligned
                // offset; abandon the unbuffered attempt and let the buffered loop copy the item.
                success = false;
                transfer_error = ERROR_NOT_SUPPORTED.0;
                break;
            }
        }

        if !success && is_direct_io_alignment_error(transfer_error) {
            // The volume refused the alignment derived from its sector size. Undo this item's
            // progress accounting, drop the partial destination and let the buffered path copy
            // the whole item (no failed item, no partial destination left behind).
            if bytes_copied > 0 {
                self.completed_bytes
                    .fetch_sub(bytes_copied, Ordering::SeqCst);
            }
            item.bytes_transferred = 0;
            source_handle.reset(INVALID_HANDLE_VALUE);
            destination_handle.reset(INVALID_HANDLE_VALUE);
            let _ = self.remove_partial_destination(destination_extended);
            self.record_direct_io_fallback(transfer_error);
            return DirectIoOutcome::Fallback;
        }

        if success {
            // `SetFilePointerEx` on a FILE_FLAG_NO_BUFFERING handle rejects the (usually unaligned)
            // final file length with ERROR_INVALID_PARAMETER, so close the unbuffered destination
            // and trim the zero-padded final sector through a buffered handle.
            destination_handle.reset(INVALID_HANDLE_VALUE);
            if let Err(error) =
                self.truncate_destination_file(destination_extended, item.bytes_transferred)
            {
                transfer_error = error;
                success = false;
            }
        }
        if success {
            if let Some(hasher) = streamed_hasher {
                if let Ok(mut hashes) = self.streamed_hashes.lock() {
                    hashes.insert(item.id, hasher.finish());
                    VERIFY_MODE_COUNTERS
                        .source_hashes_recorded
                        .fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        let finished = self.finish_streaming_transfer(
            item,
            source_extended,
            destination_extended,
            options,
            bytes_copied,
            success,
            transfer_error,
            &mut source_handle,
            &mut destination_handle,
        );
        if finished {
            DIRECT_IO_COUNTERS.completions.fetch_add(1, Ordering::SeqCst);
        }
        DirectIoOutcome::Finished(finished)
    }

    /// Real OVERLAPPED (`FILE_FLAG_OVERLAPPED`) read/write pipeline for `overlap_io_num >= 2`.
    ///
    /// Up to `overlap` operations are kept in flight; each slot reads one block and then writes the
    /// same block back at its own file offset, so out-of-order completions cannot corrupt the
    /// destination (blocks never overlap and the final length is set once at the end). When Direct
    /// I/O is also eligible the handles keep `FILE_FLAG_NO_BUFFERING`, the per-slot buffers and
    /// offsets are sector-aligned and the final partial sector is zero-padded and truncated away,
    /// exactly like the synchronous Direct I/O path. Pause stops issuing new operations, cancel
    /// calls `CancelIoEx` and drains every outstanding slot before the partial destination is
    /// removed by the shared tail.
    fn execute_overlapped_streaming_copy(
        &self,
        item: &mut JobItem,
        source_extended: &str,
        destination_extended: &str,
        buffer: &mut [u8],
        options: &CopyOptions,
        overlap: usize,
    ) -> bool {
        let direct = Self::direct_io_eligible(item, options);
        let mut alignment = 1usize;
        let mut chunk_len = buffer.len().max(1);
        let mut plan: Option<DirectIoPlan> = None;

        if direct {
            DIRECT_IO_COUNTERS.attempts.fetch_add(1, Ordering::SeqCst);
            let source_sector_bytes = volume_sector_size_for_path(source_extended);
            let destination_sector_bytes = volume_sector_size_for_path(destination_extended);
            match plan_direct_io(
                buffer.len(),
                item.size,
                source_sector_bytes,
                destination_sector_bytes,
            ) {
                Some(direct_plan) => {
                    DIRECT_IO_COUNTERS
                        .source_sector_bytes
                        .store(direct_plan.source_sector_bytes, Ordering::SeqCst);
                    DIRECT_IO_COUNTERS
                        .destination_sector_bytes
                        .store(direct_plan.destination_sector_bytes, Ordering::SeqCst);
                    DIRECT_IO_COUNTERS
                        .alignment_bytes
                        .store(direct_plan.alignment as u32, Ordering::SeqCst);
                    alignment = direct_plan.alignment;
                    chunk_len = direct_plan.chunk_bytes;
                    plan = Some(direct_plan);
                }
                None => {
                    self.record_direct_io_fallback(ERROR_NOT_SUPPORTED.0);
                    OVERLAPPED_IO_COUNTERS
                        .fallbacks
                        .fetch_add(1, Ordering::SeqCst);
                    return self.execute_buffered_streaming_copy(
                        item,
                        source_extended,
                        destination_extended,
                        buffer,
                        options,
                    );
                }
            }
        }

        let mut source_flags = FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OVERLAPPED;
        if direct {
            source_flags |= FILE_FLAG_NO_BUFFERING;
        }
        if direct {
            DIRECT_IO_COUNTERS
                .source_flags
                .store(source_flags.0, Ordering::SeqCst);
            DIRECT_IO_COUNTERS
                .alignment_bytes
                .store(alignment as u32, Ordering::SeqCst);
        }
        let mut source_handle = match self.open_streaming_source(
            source_extended,
            source_flags,
            options,
            if direct {
                Some(DirectIoFailureStage::SourceOpen)
            } else {
                None
            },
        ) {
            Ok(handle) => handle,
            Err(error) => {
                if direct && is_direct_io_alignment_error(error) {
                    self.record_direct_io_fallback(error);
                    OVERLAPPED_IO_COUNTERS
                        .fallbacks
                        .fetch_add(1, Ordering::SeqCst);
                    return self.execute_buffered_streaming_copy(
                        item,
                        source_extended,
                        destination_extended,
                        buffer,
                        options,
                    );
                }
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return false;
            }
        };

        let mut file_size = 0i64;
        // SAFETY: the source handle is valid and `file_size` is a valid out-pointer.
        let size_ok =
            unsafe { GetFileSizeEx(source_handle.get(), &mut file_size) }.is_ok() && file_size > 0;
        if !size_ok {
            source_handle.reset(INVALID_HANDLE_VALUE);
            if direct {
                self.record_direct_io_fallback(ERROR_NOT_SUPPORTED.0);
                OVERLAPPED_IO_COUNTERS
                    .fallbacks
                    .fetch_add(1, Ordering::SeqCst);
            }
            return self.execute_buffered_streaming_copy(
                item,
                source_extended,
                destination_extended,
                buffer,
                options,
            );
        }
        let mut actual_size = file_size as u64;

        let mut destination_flags = FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OVERLAPPED;
        if options.write_through {
            destination_flags |= windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        }
        if direct {
            destination_flags |= FILE_FLAG_NO_BUFFERING;
            DIRECT_IO_COUNTERS
                .destination_flags
                .store(destination_flags.0, Ordering::SeqCst);
        }
        let mut destination_handle = match self.open_streaming_destination(
            item,
            destination_extended,
            destination_flags,
            options,
            if direct {
                Some(DirectIoFailureStage::DestinationOpen)
            } else {
                None
            },
        ) {
            Ok(handle) => handle,
            Err(error) => {
                source_handle.reset(INVALID_HANDLE_VALUE);
                if direct && is_direct_io_alignment_error(error) {
                    self.record_direct_io_fallback(error);
                    OVERLAPPED_IO_COUNTERS
                        .fallbacks
                        .fetch_add(1, Ordering::SeqCst);
                    return self.execute_buffered_streaming_copy(
                        item,
                        source_extended,
                        destination_extended,
                        buffer,
                        options,
                    );
                }
                self.classify_failure(item, error, &format_error_message(error));
                self.notify_item_status(item);
                return false;
            }
        };

        let preallocate_bytes = if direct {
            align_up_u64(item.size, alignment as u64).unwrap_or(item.size)
        } else {
            item.size
        };
        if !self.preallocate_destination_space(
            item,
            destination_extended,
            &mut destination_handle,
            preallocate_bytes,
            options,
        ) {
            source_handle.reset(INVALID_HANDLE_VALUE);
            return false;
        }

        let chunk_count = ((actual_size + chunk_len as u64 - 1) / chunk_len as u64).max(1) as usize;
        let slot_count = overlap.min(chunk_count).max(1);
        let slot_extra = if direct { alignment } else { 0 };
        let mut slots: Vec<Option<Box<OverlappedSlot>>> = Vec::with_capacity(slot_count);
        for _ in 0..slot_count {
            // SAFETY: creating a manual-reset event has no preconditions.
            let event = match unsafe { CreateEventW(None, BOOL(1), BOOL(0), PCWSTR::null()) } {
                Ok(event) => ScopedHandle::new(event),
                Err(_) => {
                    let error = last_error_code();
                    source_handle.reset(INVALID_HANDLE_VALUE);
                    destination_handle.reset(INVALID_HANDLE_VALUE);
                    let _ = self.remove_partial_destination(destination_extended);
                    self.classify_failure(item, error, &format_error_message(error));
                    self.notify_item_status(item);
                    return false;
                }
            };
            let raw = vec![0u8; chunk_len + slot_extra];
            let aligned_start = if direct {
                let base = raw.as_ptr() as usize;
                (alignment - (base % alignment)) % alignment
            } else {
                0
            };
            slots.push(Some(Box::new(OverlappedSlot {
                raw,
                aligned_start,
                event,
                overlapped: OVERLAPPED::default(),
                phase: OverlappedSlotPhase::Idle,
                offset: 0,
                request_len: 0,
                actual: 0,
                padded: 0,
                issue_seq: 0,
            })));
        }

        OVERLAPPED_IO_COUNTERS.attempts.fetch_add(1, Ordering::SeqCst);
        let mut success = true;
        let mut transfer_error = 0u32;
        let mut paused_notified = false;
        let mut bytes_copied = 0u64;
        let mut next_offset = 0u64;
        let mut issue_seq = 0u64;
        let mut eof = false;
        // Non-perfect verify hashes the source while copying only when blocks are guaranteed to
        // arrive strictly in file order (`slot_count == 1`); with multiple in-flight slots,
        // completions may arrive out of order, so `verify_copied_file` uses sequential hashing.
        let mut streamed_hasher = if options.verify && !options.verify_perfect && slot_count == 1 {
            Some(crate::core::hash::StreamHasher::new(options.hash_algo))
        } else {
            None
        };

        loop {
            if self.cancel_requested.load(Ordering::SeqCst) {
                success = false;
                transfer_error = ERROR_OPERATION_ABORTED.0;
                break;
            }

            // Fill free slots while the file has data and the run is not paused.
            if !eof && !self.is_paused.load(Ordering::SeqCst) {
                loop {
                    let Some(index) = slots.iter().position(|slot| {
                        slot.as_deref()
                            .is_some_and(|s| s.phase == OverlappedSlotPhase::Idle)
                    }) else {
                        break;
                    };
                    if next_offset >= actual_size {
                        break;
                    }
                    let remaining = actual_size - next_offset;
                    let request_len = if direct {
                        match align_up_u64(remaining, alignment as u64) {
                            Some(rounded) => rounded.min(chunk_len as u64) as usize,
                            None => {
                                success = false;
                                transfer_error = ERROR_INVALID_PARAMETER.0;
                                break;
                            }
                        }
                    } else {
                        remaining.min(chunk_len as u64) as usize
                    };
                    if request_len == 0 {
                        break;
                    }
                    let Some(slot) = slots[index].as_deref_mut() else {
                        break;
                    };
                    match start_overlapped_read(
                        source_handle.get(),
                        slot,
                        next_offset,
                        request_len,
                    ) {
                        Ok(()) => {
                            slot.phase = OverlappedSlotPhase::Reading;
                            slot.issue_seq = issue_seq;
                            issue_seq += 1;
                            OVERLAPPED_IO_COUNTERS
                                .reads_issued
                                .fetch_add(1, Ordering::SeqCst);
                            OVERLAPPED_IO_COUNTERS.operation_started();
                            next_offset += request_len as u64;
                        }
                        Err(error) => {
                            success = false;
                            transfer_error = error;
                            break;
                        }
                    }
                }
            }
            if !success {
                break;
            }

            let active: Vec<usize> = slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| {
                    slot.as_deref()
                        .is_some_and(|s| s.phase != OverlappedSlotPhase::Idle)
                })
                .map(|(index, _)| index)
                .collect();
            if active.is_empty() {
                if eof || next_offset >= actual_size {
                    break;
                }
                if self.is_paused.load(Ordering::SeqCst) {
                    self.wait_if_paused(item, &mut paused_notified);
                    continue;
                }
                // No data can be issued and nothing is in flight: the copy is complete.
                break;
            }

            let handles: Vec<HANDLE> = active
                .iter()
                .filter_map(|index| slots[*index].as_deref().map(|s| s.event.get()))
                .collect();
            // SAFETY: every handle is a live event owned by the slots.
            let wait = unsafe { WaitForMultipleObjects(&handles, BOOL(0), 50) };
            if wait == WAIT_TIMEOUT {
                continue;
            }
            if wait == WAIT_FAILED {
                success = false;
                transfer_error = last_error_code();
                break;
            }
            let mut chosen = wait.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if chosen >= active.len() {
                success = false;
                transfer_error = last_error_code();
                break;
            }
            if FORCE_OUT_OF_ORDER_COMPLETIONS.load(Ordering::SeqCst) {
                // Pick the newest-issued ready completion instead of the signaled index, so the
                // pipeline processes completions in an order different from the issue order.
                for candidate in (0..active.len()).rev() {
                    // SAFETY: the event handle is live.
                    if unsafe { WaitForSingleObject(handles[candidate], 0) } == WAIT_OBJECT_0 {
                        chosen = candidate;
                        break;
                    }
                }
            }
            let slot_index = active[chosen];
            let chosen_issue_seq = slots[slot_index]
                .as_deref()
                .map(|s| s.issue_seq)
                .unwrap_or(0);
            if active.iter().any(|existing| {
                *existing != slot_index
                    && slots[*existing].as_deref().is_some_and(|s| {
                        s.phase != OverlappedSlotPhase::Idle && s.issue_seq < chosen_issue_seq
                    })
            }) {
                OVERLAPPED_IO_COUNTERS
                    .out_of_order_completions
                    .fetch_add(1, Ordering::SeqCst);
            }

            let phase = match slots[slot_index].as_deref() {
                Some(s) => s.phase,
                None => continue,
            };
            let handle = match phase {
                OverlappedSlotPhase::Reading => source_handle.get(),
                OverlappedSlotPhase::Writing => destination_handle.get(),
                OverlappedSlotPhase::Idle => continue,
            };
            let mut transferred = 0u32;
            // SAFETY: the event signaled completion for this slot's OVERLAPPED block.
            let completed = match slots[slot_index].as_deref() {
                Some(s) => unsafe {
                    GetOverlappedResult(handle, &s.overlapped, &mut transferred, BOOL(1))
                },
                None => continue,
            };
            if completed.is_err() {
                let error = last_error_code();
                if let Some(s) = slots[slot_index].as_deref_mut() {
                    s.phase = OverlappedSlotPhase::Idle;
                }
                OVERLAPPED_IO_COUNTERS.operation_finished();
                OVERLAPPED_IO_COUNTERS
                    .last_error
                    .store(error, Ordering::SeqCst);
                transfer_error = if self.cancel_requested.load(Ordering::SeqCst)
                    || error == ERROR_OPERATION_ABORTED.0
                {
                    ERROR_OPERATION_ABORTED.0
                } else {
                    error
                };
                success = false;
                break;
            }

            match phase {
                OverlappedSlotPhase::Reading => {
                    let (offset, request_len) = match slots[slot_index].as_deref() {
                        Some(s) => (s.offset, s.request_len),
                        None => continue,
                    };
                    let remaining = actual_size.saturating_sub(offset);
                    let expected_bytes = remaining.min(request_len as u64) as usize;
                    let actual = (transferred as u64).min(remaining) as usize;
                    if actual == 0 {
                        if let Some(s) = slots[slot_index].as_deref_mut() {
                            s.phase = OverlappedSlotPhase::Idle;
                        }
                        OVERLAPPED_IO_COUNTERS.operation_finished();
                        if offset < actual_size {
                            // Unexpected mid-file EOF/short read while higher offsets may exist.
                            let higher_in_flight = slots.iter().any(|other| {
                                other.as_deref().is_some_and(|s| {
                                    s.phase != OverlappedSlotPhase::Idle && s.offset > offset
                                })
                            });
                            if higher_in_flight || next_offset > offset + request_len as u64 {
                                success = false;
                                transfer_error = ERROR_READ_FAULT.0;
                                break;
                            }
                            actual_size = offset;
                        }
                        eof = true;
                        continue;
                    }
                    if actual < expected_bytes {
                        // Mid-file short read: if other slots at higher offsets are already in
                        // flight or scheduled, truncating would leave a zero hole in the output.
                        let higher_in_flight = slots.iter().any(|other| {
                            other.as_deref().is_some_and(|s| {
                                s.phase != OverlappedSlotPhase::Idle && s.offset > offset
                            })
                        });
                        if higher_in_flight || next_offset > offset + request_len as u64 {
                            if let Some(s) = slots[slot_index].as_deref_mut() {
                                s.phase = OverlappedSlotPhase::Idle;
                            }
                            OVERLAPPED_IO_COUNTERS.operation_finished();
                            success = false;
                            transfer_error = ERROR_READ_FAULT.0;
                            break;
                        }
                        eof = true;
                        actual_size = actual_size.min(offset + actual as u64);
                    } else if (transferred as usize) < request_len {
                        // Direct I/O final padded read returned all remaining bytes up to EOF.
                        eof = true;
                    }
                    let padded = if direct {
                        match align_up_usize(actual, alignment) {
                            Some(padded) => padded,
                            None => {
                                if let Some(s) = slots[slot_index].as_deref_mut() {
                                    s.phase = OverlappedSlotPhase::Idle;
                                }
                                OVERLAPPED_IO_COUNTERS.operation_finished();
                                success = false;
                                transfer_error = ERROR_INVALID_PARAMETER.0;
                                break;
                            }
                        }
                    } else {
                        actual
                    };
                    let Some(slot) = slots[slot_index].as_deref_mut() else {
                        continue;
                    };
                    if padded > actual {
                        let start = slot.aligned_start + actual;
                        slot.raw[start..start + (padded - actual)].fill(0);
                    }
                    if let Some(hasher) = streamed_hasher.as_mut() {
                        let start = slot.aligned_start;
                        hasher.update(&slot.raw[start..start + actual]);
                    }
                    slot.actual = actual;
                    slot.padded = padded;
                    match start_overlapped_write(destination_handle.get(), slot) {
                        Ok(()) => {
                            slot.phase = OverlappedSlotPhase::Writing;
                            OVERLAPPED_IO_COUNTERS
                                .writes_issued
                                .fetch_add(1, Ordering::SeqCst);
                        }
                        Err(error) => {
                            slot.phase = OverlappedSlotPhase::Idle;
                            OVERLAPPED_IO_COUNTERS.operation_finished();
                            success = false;
                            transfer_error = error;
                            break;
                        }
                    }
                }
                OverlappedSlotPhase::Writing => {
                    let (actual, padded) = match slots[slot_index].as_deref() {
                        Some(s) => (s.actual, s.padded),
                        None => continue,
                    };
                    if let Some(s) = slots[slot_index].as_deref_mut() {
                        s.phase = OverlappedSlotPhase::Idle;
                    }
                    OVERLAPPED_IO_COUNTERS.operation_finished();
                    if (transferred as usize) != padded {
                        success = false;
                        transfer_error = ERROR_WRITE_FAULT.0;
                        break;
                    }
                    bytes_copied += actual as u64;
                    item.bytes_transferred += actual as u64;
                    self.completed_bytes.fetch_add(actual as u64, Ordering::SeqCst);
                    self.record_speed_sample(actual as u64);
                    self.trigger_progress(
                        false,
                        item.id,
                        &get_file_name(&item.source),
                        item.bytes_transferred,
                        item.size,
                    );
                    if direct {
                        DIRECT_IO_COUNTERS
                            .padding_bytes
                            .fetch_add((padded - actual) as u64, Ordering::SeqCst);
                    }
                    self.maybe_cancel_after_first_chunk(item.id);

                    self.rate_limiter
                        .acquire(actual as u64, &self.cancel_requested);
                    // Deterministic test barrier (same placement as the other loops).
                    #[cfg(test)]
                    self.run_test_barriers();
                }
                OverlappedSlotPhase::Idle => continue,
            }
        }

        // Reap outstanding operations before closing the handles: cancel aborts them in the kernel,
        // then every event is waited on so no OVERLAPPED block/buffer is freed while in use.
        if !success {
            // SAFETY: both handles are live and owned by this scope.
            unsafe {
                let _ = CancelIoEx(source_handle.get(), None);
                let _ = CancelIoEx(destination_handle.get(), None);
            }
            for slot_opt in slots.iter_mut() {
                let Some(slot) = slot_opt.as_deref_mut() else {
                    continue;
                };
                if slot.phase == OverlappedSlotPhase::Idle {
                    continue;
                }
                let handle = if slot.phase == OverlappedSlotPhase::Reading {
                    source_handle.get()
                } else {
                    destination_handle.get()
                };
                // SAFETY: the event handle is live; the timeout only bounds a broken driver.
                let signalled =
                    unsafe { WaitForSingleObject(slot.event.get(), 2000) } == WAIT_OBJECT_0;
                if !signalled {
                    // The kernel may still own this heap-pinned Box<OverlappedSlot> (its
                    // OVERLAPPED block, buffer and event). Taking the Box out of the Option and
                    // forgetting it keeps its heap address valid and untouched, avoiding a
                    // kernel-induced use-after-free when the stuck driver eventually completes.
                    OVERLAPPED_IO_COUNTERS
                        .abandoned_operations
                        .fetch_add(1, Ordering::SeqCst);
                    if let Some(abandoned) = slot_opt.take() {
                        std::mem::forget(abandoned);
                    }
                    OVERLAPPED_IO_COUNTERS.operation_finished();
                    continue;
                }
                let mut transferred = 0u32;
                // SAFETY: the operation signalled completion, so the OVERLAPPED block is no
                // longer in use by the kernel and can be queried.
                unsafe {
                    let _ = GetOverlappedResult(
                        handle,
                        &slot.overlapped,
                        &mut transferred,
                        BOOL(0),
                    );
                }
                OVERLAPPED_IO_COUNTERS.operation_finished();
                slot.phase = OverlappedSlotPhase::Idle;
            }
        }

        if !success {
            if direct && is_direct_io_alignment_error(transfer_error) {
                // The volume rejected the alignment: undo this attempt and copy buffered.
                if bytes_copied > 0 {
                    self.completed_bytes
                        .fetch_sub(bytes_copied, Ordering::SeqCst);
                }
                item.bytes_transferred = 0;
                source_handle.reset(INVALID_HANDLE_VALUE);
                destination_handle.reset(INVALID_HANDLE_VALUE);
                let _ = self.remove_partial_destination(destination_extended);
                self.record_direct_io_fallback(transfer_error);
                OVERLAPPED_IO_COUNTERS
                    .fallbacks
                    .fetch_add(1, Ordering::SeqCst);
                return self.execute_buffered_streaming_copy(
                    item,
                    source_extended,
                    destination_extended,
                    buffer,
                    options,
                );
            }
            self.finish_streaming_transfer(
                item,
                source_extended,
                destination_extended,
                options,
                bytes_copied,
                false,
                transfer_error,
                &mut source_handle,
                &mut destination_handle,
            );
            return false;
        }

        if direct {
            // Close the unbuffered destination first: SetFilePointerEx rejects the usually
            // unaligned final length on a FILE_FLAG_NO_BUFFERING handle.
            destination_handle.reset(INVALID_HANDLE_VALUE);
            if let Err(error) =
                self.truncate_destination_file(destination_extended, item.bytes_transferred)
            {
                self.finish_streaming_transfer(
                    item,
                    source_extended,
                    destination_extended,
                    options,
                    bytes_copied,
                    false,
                    error,
                    &mut source_handle,
                    &mut destination_handle,
                );
                return false;
            }
        }
        if let Some(hasher) = streamed_hasher {
            if let Ok(mut hashes) = self.streamed_hashes.lock() {
                hashes.insert(item.id, hasher.finish());
                VERIFY_MODE_COUNTERS
                    .source_hashes_recorded
                    .fetch_add(1, Ordering::SeqCst);
            }
        }

        let finished = self.finish_streaming_transfer(
            item,
            source_extended,
            destination_extended,
            options,
            bytes_copied,
            true,
            0,
            &mut source_handle,
            &mut destination_handle,
        );
        if finished {
            OVERLAPPED_IO_COUNTERS
                .completions
                .fetch_add(1, Ordering::SeqCst);
            if plan.is_some() {
                DIRECT_IO_COUNTERS.completions.fetch_add(1, Ordering::SeqCst);
            }
        }
        finished
    }

    fn record_direct_io_fallback(&self, error_code: u32) {
        DIRECT_IO_COUNTERS.fallbacks.fetch_add(1, Ordering::SeqCst);
        DIRECT_IO_COUNTERS
            .last_fallback_error
            .store(error_code, Ordering::SeqCst);
    }

    /// Truncates an already-written destination to `size` bytes through a fresh buffered handle.
    ///
    /// Required after an unbuffered write: `SetFilePointerEx` on a `FILE_FLAG_NO_BUFFERING` handle
    /// rejects a length that is not a multiple of the sector size (`ERROR_INVALID_PARAMETER`),
    /// while a copied file usually is not sector aligned. Closing the unbuffered handle first also
    /// makes sure the padded final sector has reached the file system before it is trimmed off.
    fn truncate_destination_file(&self, destination_extended: &str, size: u64) -> Result<(), u32> {
        let wide = to_wide(destination_extended);
        // SAFETY: the path is NUL-terminated.
        let handle = unsafe {
            CreateFileW(
                wide_ptr(&wide),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                HANDLE(std::ptr::null_mut()),
            )
        }
        .map(ScopedHandle::new)
        .map_err(|_| last_error_code())?;
        if unsafe { SetFilePointerEx(handle.get(), size as i64, None, FILE_BEGIN) }.is_err() {
            return Err(last_error_code());
        }
        if unsafe { SetEndOfFile(handle.get()) }.is_err() {
            return Err(last_error_code());
        }
        Ok(())
    }

    fn verify_copied_file(
        &self,
        item: &mut JobItem,
        source: &str,
        destination: &str,
        algo: crate::core::hash::HashAlgo,
        rate_includes_verify: bool,
        verify_perfect: bool,
    ) -> bool {
        // `verify_perfect` selects the strategy:
        //  * true  — re-read BOTH source and destination and compare their hashes;
        //  * false — compare the destination hash with the source hash recorded while copying
        //            (falling back to the full re-read when no streaming hash exists, e.g. the
        //            CopyFileEx small-file path).
        let streamed = self
            .streamed_hashes
            .lock()
            .ok()
            .and_then(|mut hashes| hashes.remove(&item.id));
        let verify_res = if !verify_perfect {
            if let Some(expected) = streamed {
                VERIFY_MODE_COUNTERS
                    .streamed_hash_compares
                    .fetch_add(1, Ordering::SeqCst);
                hash_file_cancellable(destination, algo, &self.cancel_requested).and_then(|actual| {
                    if crate::core::simd::compare_blocks_simd(&actual, &expected).is_none() {
                        Ok(actual)
                    } else {
                        Err(ERROR_CRC.0)
                    }
                })
            } else {
                VERIFY_MODE_COUNTERS
                    .full_verify_fallbacks
                    .fetch_add(1, Ordering::SeqCst);
                verify_file_checksum_cancellable(source, destination, algo, &self.cancel_requested)
            }
        } else {
            VERIFY_MODE_COUNTERS
                .perfect_source_rechecks
                .fetch_add(1, Ordering::SeqCst);
            verify_file_checksum_cancellable(source, destination, algo, &self.cancel_requested)
        };
        if verify_res.is_ok() && rate_includes_verify {
            // Verification I/O feeds the SPEED window only. Adding `item.size` to
            // `completed_bytes` here made the progress counter exceed the total (a verified
            // 10.1 GB move reported "20.3 GB / 10.1 GB") and was written to the run log as well.
            self.record_speed_sample(item.size);
        }
        match verify_res {
            Ok(hash) => {
                if let Ok(mut map) = self.last_verified_hashes.lock() {
                    map.insert(item.id, hash);
                }
                item.verified = true;
                true
            }
            Err(mut verify_error) => {
                let mut message = format!("Checksum mismatch ({}): source and destination differ", algo.label());
                if self.cancel_requested.load(Ordering::SeqCst) {
                    verify_error = ERROR_OPERATION_ABORTED.0;
                    message = "Operation cancelled".to_owned();
                } else if verify_error != ERROR_CRC.0 {
                    message = format!(
                        "Checksum verification could not be completed: {}",
                        format_error_message(verify_error)
                    );
                }
                self.classify_failure(item, verify_error, &message);
                false
            }
        }
    }

    fn remove_staging_file(&self, staging_extended: &str) -> bool {
        remove_file_with_readonly_retry(staging_extended).is_ok()
    }

    fn remove_partial_destination(&self, destination_extended: &str) -> bool {
        remove_file_with_readonly_retry(destination_extended).is_ok()
    }

    /// Remote→remote relay (FTP/FTPS ↔ WebDAV/WebDAVS).
    ///
    /// Downloads the remote source into a unique local staging file under `%TEMP%\SuperCopy`
    /// (documented fallback `%LOCALAPPDATA%\SuperCopy\temp`) and uploads that file to the remote
    /// destination. A Move deletes the remote source only after the upload succeeded; `verify`
    /// hashes the staged file; the staging file is removed on success, failure, cancel and
    /// pause-then-cancel by [`crate::core::relay::run_relay`]. Progress, pause and cancel are
    /// forwarded to both legs.
    fn execute_remote_relay_transfer(
        &self,
        item: &mut JobItem,
        source: &RemoteEndpoint,
        destination: &RemoteEndpoint,
        options: &CopyOptions,
    ) {
        use crate::core::relay::{relay_legs_for, run_relay, RelayRequest};

        item.state = ItemState::Copying;
        self.notify_item_status(item);

        if options.transfer_mode.is_delete() {
            // Destination is empty in delete mode, so this is not normally reachable; treat it as
            // a remote source delete and never touch a staging file.
            let mut legs = relay_legs_for(source, destination);
            match legs.delete_source() {
                Ok(()) => {
                    item.state = ItemState::Done;
                    self.completed_files.fetch_add(1, Ordering::SeqCst);
                }
                Err(error) => {
                    item.state = ItemState::Failed;
                    item.error_message = crate::core::remote::mask_url_password(&format!(
                        "Remote source delete failed: {error}"
                    ));
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
            }
            self.notify_item_status(item);
            return;
        }

        if options.transfer_mode.is_verify() {
            self.execute_remote_verify_item(item, source, destination, options);
            return;
        }

        if options.dry_run {
            item.bytes_transferred = 0;
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(item);
            return;
        }

        let item_id = item.id;
        let file_name = get_file_name(&item.source);
        let total_expected = item.size;
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };
        // Conflict policy for the remote destination (a remote URL never reaches the local
        // `resolve_conflict_ext` probe, which used to silently overwrite).
        if !self.resolve_transfer_conflict(item, options, true) {
            return;
        }
        let source_label = crate::core::remote::mask_url_password(&item.source);
        let destination_label = crate::core::remote::mask_url_password(&item.destination);

        let request = RelayRequest {
            verify: options.verify,
            hash_algo: options.hash_algo,
            remove_source_on_success: item.kind == JobKind::Move || options.transfer_mode.is_move(),
            staging_directory: None,
            cancel: &self.cancel_requested,
            pause: pause_handle,
            total_bytes: total_expected,
        };
        // Re-parse after a conflict rename: the endpoints handed to the legs must carry the
        // final destination name, not the name that was found to collide.
        let mut legs = relay_legs_for(
            &RemoteEndpoint::parse(&item.source),
            &RemoteEndpoint::parse(&item.destination),
        );
        let result = run_relay(&mut *legs, &request, &mut |bytes_now| {
            self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
        });

        match result {
            Ok(relayed) => {
                item.verified = options.verify;
                item.bytes_transferred = relayed.bytes_uploaded;
                item.state = ItemState::Done;
                self.completed_bytes
                    .fetch_add(relayed.bytes_uploaded, Ordering::SeqCst);
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.record_speed_sample(relayed.bytes_uploaded);
                // A remote→remote Move whose source could not be deleted still delivered every
                // byte: report the failure as an item warning instead of failing the transfer.
                if let Some(warning) = relayed.source_delete_warning.as_deref() {
                    self.warn_item(
                        item,
                        format!("the Move source could not be deleted: {warning}"),
                    );
                }
                self.notify_item_status(item);
                let final_size = if total_expected > 0 {
                    total_expected
                } else {
                    relayed.bytes_uploaded
                };
                self.trigger_progress(
                    false,
                    item_id,
                    &file_name,
                    relayed.bytes_uploaded,
                    final_size,
                );
            }
            Err(error) => {
                if error.cancelled || self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_message = "Operation cancelled".to_owned();
                } else {
                    item.state = ItemState::Failed;
                    item.error_message = crate::core::remote::mask_url_password(&format!(
                        "Remote relay failed — {} [source '{}' -> destination '{}']",
                        error.describe(),
                        source_label,
                        destination_label
                    ));
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
                self.notify_item_status(item);
            }
        }
    }

    /// Remote-aware directory item: creates/removes directories through the matching transport.
    fn process_remote_directory_item(&self, item: &mut JobItem, options: &CopyOptions) {
        let source = RemoteEndpoint::parse(&item.source);
        let destination = RemoteEndpoint::parse(&item.destination);

        if options.transfer_mode.is_delete() {
            // Removed by `finalize_directory_moves` deepest-first after the children.
            self.directory_moves
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(item.clone());
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(item);
            return;
        }

        if options.transfer_mode.is_verify() || options.dry_run {
            if options.transfer_mode.is_verify() && !item.destination.is_empty() && !destination.is_remote() && !directory_exists(&item.destination) {
                self.classify_failure(
                    item,
                    ERROR_PATH_NOT_FOUND.0,
                    "Destination directory does not exist",
                );
                self.notify_item_status(item);
                return;
            }
            item.state = ItemState::Done;
            self.completed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(item);
            return;
        }

        if matches!(
            options.transfer_mode,
            TransferMode::ExistSizeDate | TransferMode::ExistNewer
        ) {
            let exists = if destination.is_remote() {
                crate::core::relay::remote_exists_with_injection(&destination).unwrap_or(false)
            } else {
                directory_exists(&item.destination)
            };
            if !exists {
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return;
            }
        }

        let created = if destination.is_remote() {
            self.create_remote_directory_tree(&destination)
        } else if ensure_directory_exists(&item.destination) {
            Ok(())
        } else {
            Err(format!(
                "Could not create destination directory: {}",
                format_error_message(last_error_code())
            ))
        };

        match created {
            Ok(()) => {
                if (item.kind == JobKind::Move || options.transfer_mode.is_move())
                    && source.is_remote()
                {
                    // Removed deepest-first by `finalize_directory_moves` after the children.
                    self.directory_moves
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(item.clone());
                }
                item.state = ItemState::Done;
                self.completed_files.fetch_add(1, Ordering::SeqCst);
            }
            Err(error) => {
                item.state = ItemState::Failed;
                item.error_message = error;
                self.failed_files.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.notify_item_status(item);
    }

    /// Deletes one remote file through its transport client.
    fn remove_remote_file_path(&self, endpoint: &RemoteEndpoint) -> Result<(), String> {
        match endpoint {
            RemoteEndpoint::Ftp {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let client =
                    FtpClient::new().map_err(|error| format!("FTP initialization failed: {}", error))?;
                let session = client
                    .connect_with_options(
                        host,
                        *port,
                        user.as_deref(),
                        pass.as_deref(),
                        *use_ssl,
                        crate::core::remote::site_connect_options(host, *port, user.as_deref()),
                    )
                    .map_err(|error| format!("FTP connection to {}:{} failed: {}", host, port, error))?;
                session.delete_file(path)
            }
            RemoteEndpoint::WebDav {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let (_, accept_untrusted) =
                    crate::core::remote::site_connect_flags(host, *port, user.as_deref());
                let session = crate::core::remote::webdav::WebDavSession::connect(
                    host,
                    *port,
                    *use_ssl,
                    user.as_deref(),
                    pass.as_deref(),
                    accept_untrusted,
                    "/",
                    60,
                )
                .map_err(|error| format!("WebDAV connection to {}:{} failed: {}", host, port, error))?;
                session.delete(path)
            }
            RemoteEndpoint::Sftp {
                host,
                port,
                user,
                pass,
                path,
            } => {
                let client = SftpClient::new()
                    .map_err(|error| format!("SFTP initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, user.as_deref().unwrap_or(""), pass.as_deref())
                    .map_err(|error| format!("SFTP connection to {}:{} failed: {}", host, port, error))?;
                session.remove_file(path)
            }
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                let client = NfsClient::new()
                    .map_err(|error| format!("NFS initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, *mount_port, export, *uid, *gid)
                    .map_err(|error| format!("NFS mount of '{}' on {} failed: {}", export, host, error))?;
                session.remove_file(path)
            }
            _ => Err("the endpoint is not remote".to_string()),
        }
    }

    /// Creates a remote directory tree through the matching transport client.
    fn create_remote_directory_tree(&self, endpoint: &RemoteEndpoint) -> Result<(), String> {
        match endpoint {
            RemoteEndpoint::Ftp {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let client =
                    FtpClient::new().map_err(|error| format!("FTP initialization failed: {}", error))?;
                let session = client
                    .connect_with_options(
                        host,
                        *port,
                        user.as_deref(),
                        pass.as_deref(),
                        *use_ssl,
                        crate::core::remote::site_connect_options(host, *port, user.as_deref()),
                    )
                    .map_err(|error| format!("FTP connection to {}:{} failed: {}", host, port, error))?;
                session.create_directory_all(path)
            }
            RemoteEndpoint::WebDav {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let (_, accept_untrusted) =
                    crate::core::remote::site_connect_flags(host, *port, user.as_deref());
                let session = crate::core::remote::webdav::WebDavSession::connect(
                    host,
                    *port,
                    *use_ssl,
                    user.as_deref(),
                    pass.as_deref(),
                    accept_untrusted,
                    "/",
                    60,
                )
                .map_err(|error| format!("WebDAV connection to {}:{} failed: {}", host, port, error))?;
                session.create_directory_all(path)
            }
            RemoteEndpoint::Sftp {
                host,
                port,
                user,
                pass,
                path,
            } => {
                let client = SftpClient::new()
                    .map_err(|error| format!("SFTP initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, user.as_deref().unwrap_or(""), pass.as_deref())
                    .map_err(|error| format!("SFTP connection to {}:{} failed: {}", host, port, error))?;
                session.create_directory_all(path)
            }
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                let client = NfsClient::new()
                    .map_err(|error| format!("NFS initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, *mount_port, export, *uid, *gid)
                    .map_err(|error| format!("NFS mount of '{}' on {} failed: {}", export, host, error))?;
                session.create_directory_all(path)
            }
            _ => Err("the endpoint is not remote".to_string()),
        }
    }

    /// Removes a remote directory through the matching transport client.
    fn remove_remote_directory_path(&self, endpoint: &RemoteEndpoint) -> Result<(), String> {
        match endpoint {
            RemoteEndpoint::Ftp {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let client =
                    FtpClient::new().map_err(|error| format!("FTP initialization failed: {}", error))?;
                let session = client
                    .connect_with_options(
                        host,
                        *port,
                        user.as_deref(),
                        pass.as_deref(),
                        *use_ssl,
                        crate::core::remote::site_connect_options(host, *port, user.as_deref()),
                    )
                    .map_err(|error| format!("FTP connection to {}:{} failed: {}", host, port, error))?;
                session.remove_directory(path)
            }
            RemoteEndpoint::WebDav {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let (_, accept_untrusted) =
                    crate::core::remote::site_connect_flags(host, *port, user.as_deref());
                let session = crate::core::remote::webdav::WebDavSession::connect(
                    host,
                    *port,
                    *use_ssl,
                    user.as_deref(),
                    pass.as_deref(),
                    accept_untrusted,
                    "/",
                    60,
                )
                .map_err(|error| format!("WebDAV connection to {}:{} failed: {}", host, port, error))?;
                session.delete(path)
            }
            RemoteEndpoint::Sftp {
                host,
                port,
                user,
                pass,
                path,
            } => {
                let client = SftpClient::new()
                    .map_err(|error| format!("SFTP initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, user.as_deref().unwrap_or(""), pass.as_deref())
                    .map_err(|error| format!("SFTP connection to {}:{} failed: {}", host, port, error))?;
                session.remove_directory(path)
            }
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                let client = NfsClient::new()
                    .map_err(|error| format!("NFS initialization failed: {}", error))?;
                let mut session = client
                    .connect(host, *port, *mount_port, export, *uid, *gid)
                    .map_err(|error| format!("NFS mount of '{}' on {} failed: {}", export, host, error))?;
                session.remove_directory(path)
            }
            _ => Err("the endpoint is not remote".to_string()),
        }
    }

    /// Unique local staging sibling for a staged remote download (`<dest>.supercopy_tmp_N`).
    fn download_staging_path(destination: &str) -> String {
        make_staging_path(&to_extended_path(destination))
    }

    /// Commits a completed staged download: rename it over the destination in one step.
    ///
    /// `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` is atomic on one volume, so the destination is
    /// either the previous file or the fully downloaded one — never a half-written file. A
    /// read-only destination is cleared and retried once (same policy as the local copy path).
    fn commit_staged_download(
        &self,
        staging_extended: &str,
        destination: &str,
        force_overwrite_readonly: bool,
    ) -> Result<(), u32> {
        let destination_extended = to_extended_path(destination);
        let staging_wide = to_wide(staging_extended);
        let destination_wide = to_wide(&destination_extended);
        let options = self.options_snapshot();
        let mut saved = None;
        let mut attempt = 0;
        let result = loop {
            if self.cancel_requested.load(Ordering::Acquire) {
                break Err(ERROR_OPERATION_ABORTED.0);
            }
            if unsafe { MoveFileExW(wide_ptr(&staging_wide), wide_ptr(&destination_wide),
                MOVEFILE_REPLACE_EXISTING) }.is_ok() {
                return Ok(());
            }
            let code = last_error_code();
            if code == ERROR_ACCESS_DENIED.0 && force_overwrite_readonly && saved.is_none() {
                let old = get_attributes(destination);
                if old != INVALID_FILE_ATTRIBUTES && old & FILE_ATTRIBUTE_READONLY.0 != 0 {
                    saved = Some(old);
                    clear_read_only(destination);
                    continue;
                }
            }
            if crate::core::retry_policy::is_transient_error(Some(code), "")
                && attempt < options.retry_count
            {
                let mut delay = crate::core::retry_policy::backoff_delay_ms(
                    attempt as u32,
                    options.retry_delay_ms.max(200),
                );
                while delay > 0 && !self.cancel_requested.load(Ordering::Acquire) {
                    let slice = delay.min(25);
                    std::thread::sleep(Duration::from_millis(slice as u64));
                    delay -= slice;
                }
                attempt += 1;
                continue;
            }
            let executable = std::path::Path::new(destination).extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("dll"));
            if executable && (code == ERROR_SHARING_VIOLATION.0 || code == ERROR_USER_MAPPED_FILE_CODE
                || code == ERROR_ACCESS_DENIED.0)
                && (saved.is_some() || get_attributes(destination) & FILE_ATTRIBUTE_READONLY.0 == 0) {
                break try_rename_aside_replace(staging_extended, &destination_extended);
            }
            break Err(code);
        };
        if result.is_err() {
            if let Some(attrs) = saved { set_attributes(destination, attrs); }
        }
        result
    }

    /// Runs one remote→local leg through a staging sibling and commits it atomically.
    ///
    /// `download` is handed the staging path instead of the real destination. A failure, a cancel
    /// or a failed verification removes only the staging file, so the destination keeps its
    /// previous contents (before this, a partial download overwrote the destination and was then
    /// deleted — the t9 finding).
    fn run_staged_remote_download<F>(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        download: F,
    ) -> Result<u64, String>
    where
        F: FnOnce(&str) -> Result<u64, String>,
    {
        let destination = item.destination.clone();
        let parent = get_parent_directory(&destination);
        if !parent.is_empty() {
            ensure_directory_exists(&parent);
        }
        // A crashed run can leave `<dest>.supercopy_tmp_*` siblings behind; they are never the
        // current transfer's file (the staging name is unique), so reaping them first is safe.
        let _ = crate::core::relay::reap_stale_staging_siblings(
            &destination,
            crate::core::relay::STAGING_REAP_MIN_AGE,
        );
        let staging = Self::download_staging_path(&destination);
        let bytes = match download(&staging) {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = self.remove_staging_file(&to_extended_path(&staging));
                return Err(error);
            }
        };
        if self.cancel_requested.load(Ordering::SeqCst) {
            let _ = self.remove_staging_file(&to_extended_path(&staging));
            return Err("Transfer cancelled".to_owned());
        }
        if options.verify {
            if let Err(error) =
                self.verify_remote_download(item, options, &staging, bytes)
            {
                let _ = self.remove_staging_file(&to_extended_path(&staging));
                return Err(error);
            }
            item.verified = true;
        }
        let staging_extended = to_extended_path(&staging);
        if let Err(error) = self.commit_staged_download(
            &staging_extended,
            &destination,
            options.force_overwrite_readonly,
        ) {
            let _ = self.remove_staging_file(&staging_extended);
            return Err(format!(
                "The downloaded file could not be moved into place: {}",
                format_error_message(error)
            ));
        }
        Ok(bytes)
    }

    /// Verifies a completed remote→local download against the server.
    ///
    /// Single-leg remote transfers used to ignore `verify` completely. There is no source-side
    /// hash to compare with (the "source" is the server), so:
    /// * the server's own reported size must equal the bytes downloaded — always;
    /// * `verify_perfect` downloads the remote file a second time and compares both hashes.
    ///
    /// Any mismatch is reported as a failure; the caller has not touched the destination yet.
    fn verify_remote_download(
        &self,
        item: &JobItem,
        options: &CopyOptions,
        staging: &str,
        bytes: u64,
    ) -> Result<(), String> {
        let endpoint = RemoteEndpoint::parse(&item.source);
        if !endpoint.is_remote() {
            return Ok(());
        }
        let reported = crate::core::relay::remote_file_size(&endpoint)
            .map_err(|error| format!("Verification failed: {error}"))?
            .ok_or_else(|| {
                format!(
                    "Verification failed: the server does not report a size for '{}', so the \
                     download cannot be verified",
                    crate::core::remote::mask_url_password(&item.source)
                )
            })?;
        if reported != bytes {
            return Err(format!(
                "Verification failed: the server reports {reported} bytes but {bytes} were \
                 downloaded"
            ));
        }
        if !options.verify_perfect {
            return Ok(());
        }
        let second = Self::download_staging_path(&item.destination);
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };
        let second_result = crate::core::relay::download_remote_to(
            &endpoint,
            &second,
            &self.cancel_requested,
            pause_handle,
        );
        let outcome = match second_result {
            Ok(_) => {
                let first_hash =
                    hash_file_cancellable(staging, options.hash_algo, &self.cancel_requested);
                let second_hash =
                    hash_file_cancellable(&second, options.hash_algo, &self.cancel_requested);
                match (first_hash, second_hash) {
                    (Ok(first), Ok(second_hash)) if first == second_hash => Ok(()),
                    (Ok(_), Ok(_)) => Err(
                        "Verification failed: the second download of the source differs from the \
                         first (the file changed or the transfer is corrupt)"
                            .to_owned(),
                    ),
                    (Err(code), _) | (_, Err(code)) => Err(format!(
                        "Verification failed: hashing the download failed: {}",
                        format_error_message(code)
                    )),
                }
            }
            Err(error) => Err(format!("Verification failed: {error}")),
        };
        let _ = self.remove_staging_file(&to_extended_path(&second));
        outcome
    }

    /// Verifies a completed local→remote upload against the server.
    ///
    /// Single-leg uploads used to ignore `verify` completely. The server must report the same size
    /// as the local source; `verify_perfect` additionally downloads the uploaded object back and
    /// compares its hash with the local file.
    fn verify_remote_upload(
        &self,
        item: &JobItem,
        options: &CopyOptions,
        bytes: u64,
    ) -> Result<(), String> {
        if !options.verify {
            return Ok(());
        }
        let endpoint = RemoteEndpoint::parse(&item.destination);
        if !endpoint.is_remote() {
            return Ok(());
        }
        let local_size = get_file_size(&item.source);
        if local_size > 0 && local_size != bytes {
            return Err(format!(
                "Verification failed: the local source is {local_size} bytes but {bytes} were \
                 uploaded"
            ));
        }
        let reported = crate::core::relay::remote_file_size(&endpoint)
            .map_err(|error| format!("Verification failed: {error}"))?
            .ok_or_else(|| {
                format!(
                    "Verification failed: the server does not report a size for '{}', so the \
                     upload cannot be verified",
                    crate::core::remote::mask_url_password(&item.destination)
                )
            })?;
        if reported != bytes {
            return Err(format!(
                "Verification failed: the server holds {reported} bytes but {bytes} were uploaded"
            ));
        }
        if !options.verify_perfect {
            return Ok(());
        }
        let staging_dir = crate::core::relay::relay_staging_directory();
        if let Err(error) = std::fs::create_dir_all(&staging_dir) {
            return Err(format!(
                "Verification failed: could not prepare local staging directory '{}': {error}",
                staging_dir.display()
            ));
        }
        let scratch = staging_dir
            .join(format!(
                "supercopy_verify_{}_{}.part",
                unsafe { GetCurrentProcessId() },
                STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
            ))
            .to_string_lossy()
            .into_owned();
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };
        let outcome = match crate::core::relay::download_remote_to(
            &endpoint,
            &scratch,
            &self.cancel_requested,
            pause_handle,
        ) {
            Ok(_) => {
                let local_hash =
                    hash_file_cancellable(&item.source, options.hash_algo, &self.cancel_requested);
                let remote_hash =
                    hash_file_cancellable(&scratch, options.hash_algo, &self.cancel_requested);
                match (local_hash, remote_hash) {
                    (Ok(local), Ok(remote)) if local == remote => Ok(()),
                    (Ok(_), Ok(_)) => Err(
                        "Verification failed: the uploaded file differs from the local source"
                            .to_owned(),
                    ),
                    (Err(code), _) | (_, Err(code)) => Err(format!(
                        "Verification failed: hashing failed: {}",
                        format_error_message(code)
                    )),
                }
            }
            Err(error) => Err(format!("Verification failed: {error}")),
        };
        let _ = self.remove_staging_file(&to_extended_path(&scratch));
        outcome
    }

    /// SFTP download (`download = true`) or upload for one item.
    #[allow(clippy::too_many_arguments)]
    fn execute_sftp_transfer(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        host: &str,
        port: u16,
        user: Option<&str>,
        pass: Option<&str>,
        path: &str,
        download: bool,
        scratch: &mut WorkerScratch<'_>,
    ) {
        let Some(user) = user.filter(|name| !name.is_empty()) else {
            item.state = ItemState::Failed;
            item.error_message = format!(
                "SFTP connection to {}:{} failed: a user name is required",
                host, port
            );
            self.failed_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(item);
            return;
        };
        let pool_key = crate::core::remote::session_pool::SftpPoolKey {
            host: host.to_ascii_lowercase(),
            port,
            user: user.to_owned(),
        };
        let connect_sftp = || -> Result<crate::core::remote::ssh::sftp::SftpSession, String> {
            let client = SftpClient::new().map_err(|e| format!("SFTP initialization failed: {e}"))?;
            client
                .connect(host, port, user, pass)
                .map_err(|e| format!("SFTP connection to {host}:{port} failed: {e}"))
        };
        let (mut session, reused) = match scratch.remote_sessions.sftp.take_or_connect(&pool_key, connect_sftp) {
            Ok(pair) => pair,
            Err(error) => {
                item.state = ItemState::Failed;
                item.error_message = error;
                self.failed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return;
            }
        };

        let item_id = item.id;
        let file_name = get_file_name(&item.source);
        let total_expected = item.size;
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };

        let mut streamed_bytes = 0u64;
        let mut run_sftp_leg = |sess: &mut crate::core::remote::ssh::sftp::SftpSession, streamed: &mut u64| {
            if download {
                self.run_staged_remote_download(item, options, |staging| {
                    sess.download_file_streaming(
                        path,
                        staging,
                        &self.cancel_requested,
                        pause_handle,
                        |bytes_now| {
                            self.throttle_stream_delta(streamed, bytes_now);
                            self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                        },
                    )
                })
            } else {
                sess.upload_file_streaming(
                    &item.source,
                    path,
                    &self.cancel_requested,
                    pause_handle,
                    |bytes_now| {
                        self.throttle_stream_delta(streamed, bytes_now);
                        self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                    },
                )
            }
        };
        let mut result = run_sftp_leg(&mut session, &mut streamed_bytes);
        if result.is_err() && reused && !self.cancel_requested.load(Ordering::SeqCst) {
            self.rollback_streamed_bytes(streamed_bytes);
            streamed_bytes = 0;
            session.disconnect("reconnecting stale pooled session");
            match connect_sftp() {
                Ok(fresh) => {
                    session = fresh;
                    result = run_sftp_leg(&mut session, &mut streamed_bytes);
                }
                Err(err) => result = Err(err),
            }
        }

        match result {
            Ok(bytes) => {
                // A single-leg upload is only done once the server's own view (size, and a
                // re-read hash for perfect verify) agrees with the local source.
                if !download && !self.finalize_remote_upload_verify(item, options, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    session.disconnect("verification failed");
                    return;
                }
                // A cancel that landed after the last byte is a cancelled run, not a success — and
                // a cancelled Move never deletes the source (same rule as the relay path).
                if self.transport_result_after_cancel(item, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    session.disconnect("transfer cancelled");
                    return;
                }
                // The Move source delete is part of the transfer contract: report a failure as an
                // item warning instead of swallowing it (the bytes did reach the destination).
                if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                    let deletion = if download {
                        session.remove_file(path)
                    } else {
                        let source_ext = to_extended_path(&item.source);
                        secure_delete_file(&source_ext, options.wipe_and_delete, options.nsa_wipe)
                            .or_else(|e| std::fs::remove_file(&item.source).map_err(|_| e))
                            .map_err(format_error_message)
                    };
                    if let Err(error) = deletion {
                        self.warn_item(
                            item,
                            format!("the Move source could not be deleted: {error}"),
                        );
                    }
                }
                item.bytes_transferred = bytes;
                item.state = ItemState::Done;
                let remaining = bytes.saturating_sub(streamed_bytes);
                if remaining > 0 {
                    self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                    self.record_speed_sample(remaining);
                }
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                self.trigger_progress(false, item_id, &file_name, bytes, bytes);
                scratch.remote_sessions.sftp.put(pool_key, session);
                return;
            }
            Err(error) => {
                self.rollback_streamed_bytes(streamed_bytes);
                if self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_message = "Transfer cancelled".to_string();
                } else {
                    item.state = ItemState::Failed;
                    item.error_message = error;
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
                self.notify_item_status(item);
            }
        }
        session.disconnect("transfer failed or cancelled");
    }

    /// Applies `CopyOptions::conflict` to a transfer whose destination may be remote.
    ///
    /// The local [`resolve_conflict_ext`] probes only paths the local file APIs can see, so a
    /// remote destination URL always looked "absent" and was silently overwritten regardless of
    /// the chosen policy. This mirrors the local policy (including the Ask→Overwrite default for
    /// overwrite-style transfer modes) against a remote existence probe and, for
    /// [`crate::core::types::ConflictPolicy::Rename`], generates a free remote name.
    ///
    /// Returns `false` when the item must not proceed (skipped, cancelled, or the rename failed);
    /// the item's terminal state and the counters are updated here.
    fn resolve_transfer_conflict(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        destination_is_remote: bool,
    ) -> bool {
        let conflict_callback = self.lock_callbacks().conflict.clone();
        let no_overwrite = matches!(
            options.transfer_mode,
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
        );
        let effective = if no_overwrite {
            crate::core::types::ConflictPolicy::Skip
        } else if options.conflict == crate::core::types::ConflictPolicy::Ask
            && conflict_callback.is_none()
            && matches!(
                options.transfer_mode,
                TransferMode::CopyOverwrite
                    | TransferMode::MoveOverwrite
                    | TransferMode::ExistSizeDate
                    | TransferMode::ExistNewer
                    | TransferMode::SyncSizeDate
                    | TransferMode::SyncNewer
            ) {
            crate::core::types::ConflictPolicy::Overwrite
        } else {
            options.conflict
        };
        let exist_only = matches!(
            options.transfer_mode,
            TransferMode::ExistSizeDate | TransferMode::ExistNewer
        );
        // Overwrite needs no probe unless we must enforce `Exist*` (update existing only).
        if !exist_only && effective == crate::core::types::ConflictPolicy::Overwrite {
            return true;
        }

        let exists = if destination_is_remote {
            match crate::core::relay::remote_exists_with_injection(&RemoteEndpoint::parse(
                &item.destination,
            )) {
                Ok(exists) => exists,
                // A probe failure must not invent a conflict: the transfer's own error reporting
                // is more accurate than failing the item here.
                Err(_) => return !exist_only,
            }
        } else {
            file_exists(&item.destination) || directory_exists(&item.destination)
        };
        if !exists {
            if exist_only {
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return false;
            }
            return true;
        }
        if effective == crate::core::types::ConflictPolicy::Overwrite {
            // In `Exist*` modes where destination exists and policy resolved to Overwrite, proceed.
            return true;
        }

        let resolution = match effective {
            crate::core::types::ConflictPolicy::Overwrite => ConflictResolution::Overwrite,
            crate::core::types::ConflictPolicy::OverwriteIfOlderOrDiff => {
                if !destination_is_remote
                    && should_skip_older_or_diff(&item.source, &item.destination)
                {
                    ConflictResolution::Skip
                } else {
                    ConflictResolution::Overwrite
                }
            }
            crate::core::types::ConflictPolicy::Skip => ConflictResolution::Skip,
            crate::core::types::ConflictPolicy::Rename => ConflictResolution::Rename,
            crate::core::types::ConflictPolicy::Ask => match conflict_callback {
                // A throwing conflict callback resolves to Skip, never Overwrite.
                Some(callback) => catch_unwind(AssertUnwindSafe(|| {
                    callback(item, &item.destination)
                }))
                .unwrap_or(ConflictResolution::Skip),
                None => ConflictResolution::Skip,
            },
        };

        match resolution {
            ConflictResolution::Overwrite => true,
            ConflictResolution::Skip => {
                item.state = ItemState::Skipped;
                self.skipped_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                false
            }
            ConflictResolution::Cancel => {
                self.cancel();
                item.state = ItemState::Cancelled;
                self.notify_item_status(item);
                false
            }
            ConflictResolution::Rename => {
                if destination_is_remote {
                    let endpoint = RemoteEndpoint::parse(&item.destination);
                    match crate::core::relay::unique_remote_path(&endpoint).and_then(|unique| {
                        // Rebuild from the URL the user supplied, not from the parsed endpoint:
                        // the endpoint carries the password resolved from the saved site, and this
                        // destination is logged and rendered.
                        let new_path =
                            crate::core::relay::remote_endpoint_path(&unique).to_owned();
                        crate::core::relay::remote_url_with_path(&item.destination, &new_path)
                            .ok_or_else(|| {
                                "the remote destination URL could not be rebuilt".to_owned()
                            })
                    }) {
                        Ok(url) => {
                            item.destination = url;
                            true
                        }
                        Err(error) => {
                            item.state = ItemState::Failed;
                            item.error_message = crate::core::remote::mask_url_password(&format!(
                                "Remote rename failed: {error}"
                            ));
                            self.failed_files.fetch_add(1, Ordering::SeqCst);
                            self.notify_item_status(item);
                            false
                        }
                    }
                } else {
                    let directory = get_parent_directory(&item.destination);
                    item.destination = crate::core::rename::generate_unique_renamed_path(
                        &item.source,
                        &directory,
                        &options.rename_template,
                        item.size,
                    );
                    true
                }
            }
        }
    }

    /// NFSv3 download (`download = true`) or upload for one item.
    #[allow(clippy::too_many_arguments)]
    fn execute_nfs_transfer(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        host: &str,
        port: u16,
        mount_port: u16,
        export: &str,
        path: &str,
        uid: u32,
        gid: u32,
        download: bool,
        scratch: &mut WorkerScratch<'_>,
    ) {
        let pool_key = crate::core::remote::session_pool::NfsPoolKey {
            host: host.to_ascii_lowercase(),
            port,
            mount_port,
            export: export.to_owned(),
            uid,
            gid,
        };
        let connect_nfs = || -> Result<crate::core::remote::nfs::client::NfsSession, String> {
            let client = NfsClient::new().map_err(|e| format!("NFS initialization failed: {e}"))?;
            client
                .connect(host, port, mount_port, export, uid, gid)
                .map_err(|e| format!("NFS mount of '{export}' on {host} failed: {e}"))
        };
        let (mut session, reused) = match scratch.remote_sessions.nfs.take_or_connect(&pool_key, connect_nfs) {
            Ok(pair) => pair,
            Err(error) => {
                item.state = ItemState::Failed;
                item.error_message = error;
                self.failed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return;
            }
        };

        let item_id = item.id;
        let file_name = get_file_name(&item.source);
        let total_expected = item.size;
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };

        let mut streamed_bytes = 0u64;
        let mut run_nfs_leg = |sess: &mut crate::core::remote::nfs::client::NfsSession, streamed: &mut u64| {
            if download {
                self.run_staged_remote_download(item, options, |staging| {
                    sess.download_file_streaming(
                        path,
                        staging,
                        &self.cancel_requested,
                        pause_handle,
                        |bytes_now| {
                            self.throttle_stream_delta(streamed, bytes_now);
                            self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                        },
                    )
                })
            } else {
                sess.upload_file_streaming(
                    &item.source,
                    path,
                    &self.cancel_requested,
                    pause_handle,
                    |bytes_now| {
                        self.throttle_stream_delta(streamed, bytes_now);
                        self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                    },
                )
            }
        };
        let mut result = run_nfs_leg(&mut session, &mut streamed_bytes);
        if result.is_err() && reused && !self.cancel_requested.load(Ordering::SeqCst) {
            self.rollback_streamed_bytes(streamed_bytes);
            streamed_bytes = 0;
            session.disconnect("reconnecting stale pooled session");
            match connect_nfs() {
                Ok(fresh) => {
                    session = fresh;
                    result = run_nfs_leg(&mut session, &mut streamed_bytes);
                }
                Err(err) => result = Err(err),
            }
        }

        match result {
            Ok(bytes) => {
                if !download && !self.finalize_remote_upload_verify(item, options, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    session.disconnect("verification failed");
                    return;
                }
                // A cancel that landed after the last byte is a cancelled run, not a success — and
                // a cancelled Move never deletes the source (same rule as the relay path).
                if self.transport_result_after_cancel(item, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    session.disconnect("transfer cancelled");
                    return;
                }
                // The Move source delete is part of the transfer contract: report a failure as an
                // item warning instead of swallowing it (the bytes did reach the destination).
                if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                    let deletion = if download {
                        session.remove_file(path)
                    } else {
                        let source_ext = to_extended_path(&item.source);
                        secure_delete_file(&source_ext, options.wipe_and_delete, options.nsa_wipe)
                            .or_else(|e| std::fs::remove_file(&item.source).map_err(|_| e))
                            .map_err(format_error_message)
                    };
                    if let Err(error) = deletion {
                        self.warn_item(
                            item,
                            format!("the Move source could not be deleted: {error}"),
                        );
                    }
                }
                item.bytes_transferred = bytes;
                item.state = ItemState::Done;
                let remaining = bytes.saturating_sub(streamed_bytes);
                if remaining > 0 {
                    self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                    self.record_speed_sample(remaining);
                }
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                self.trigger_progress(false, item_id, &file_name, bytes, bytes);
                scratch.remote_sessions.nfs.put(pool_key, session);
                return;
            }
            Err(error) => {
                self.rollback_streamed_bytes(streamed_bytes);
                if self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_message = "Transfer cancelled".to_string();
                } else {
                    item.state = ItemState::Failed;
                    item.error_message = error;
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
                self.notify_item_status(item);
            }
        }
        session.disconnect("transfer complete");
    }

    fn execute_ftp_transfer(&self, item: &mut JobItem, options: &CopyOptions, scratch: &mut WorkerScratch<'_>) {
        let src_endpoint = RemoteEndpoint::parse(&item.source);
        let dst_endpoint = RemoteEndpoint::parse(&item.destination);

        // Defensive: remote→remote items are intercepted in `process_item` before any local file
        // API; keep the same routing here so no download leg can ever receive a remote URL as its
        // local destination.
        if src_endpoint.is_remote() && dst_endpoint.is_remote() {
            self.execute_remote_relay_transfer(item, &src_endpoint, &dst_endpoint, options);
            return;
        }

        // Same-name policy for a remote destination (the local resolver cannot see it) and for a
        // remote source downloaded onto an existing local file (remote routing happens before the
        // local conflict block in `process_file_item`).
        if !self.resolve_transfer_conflict(item, options, dst_endpoint.is_remote()) {
            return;
        }
        // A rename rewrote `item.destination`: re-parse so the transfers below use the new name.
        let dst_endpoint = RemoteEndpoint::parse(&item.destination);

        match (&src_endpoint, &dst_endpoint) {
            (RemoteEndpoint::Ftp { host, port, user, pass, path, use_ssl }, _) => {
                let Some(client) = scratch.remote_sessions.ftp_client else {
                    item.state = ItemState::Failed;
                    item.error_message = "FTP initialization failed".to_owned();
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(item);
                    return;
                };
                let pool_key = crate::core::remote::session_pool::FtpPoolKey {
                    host: host.to_ascii_lowercase(),
                    port: *port,
                    user: user.clone(),
                    use_ssl: *use_ssl,
                };
                let connect_ftp = || {
                    client
                        .connect_with_options(
                            host,
                            *port,
                            user.as_deref(),
                            pass.as_deref(),
                            *use_ssl,
                            crate::core::remote::site_connect_options(host, *port, user.as_deref()),
                        )
                        .map_err(|e| format!("FTP connection to {host}:{port} failed: {e}"))
                };
                let (mut session, reused) = match scratch.remote_sessions.ftp.take_or_connect(&pool_key, connect_ftp) {
                    Ok(pair) => pair,
                    Err(e) => {
                        item.state = ItemState::Failed;
                        item.error_message = e;
                        self.failed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(item);
                        return;
                    }
                };

                let item_id = item.id;
                let file_name = get_file_name(&item.source);
                let total_expected = item.size;
                let pause_handle = if self.pause_event.is_valid() {
                    Some(self.pause_event.get())
                } else {
                    None
                };

                let mut streamed_bytes = 0u64;
                let mut run_ftp_dl = |sess: &crate::core::remote::ftp::FtpSession<'_>, streamed: &mut u64| {
                    self.run_staged_remote_download(item, options, |staging| {
                        sess.download_file_streaming(
                            path,
                            staging,
                            &self.cancel_requested,
                            pause_handle,
                            |bytes_now| {
                                self.throttle_stream_delta(streamed, bytes_now);
                                self.trigger_progress(
                                    false,
                                    item_id,
                                    &file_name,
                                    bytes_now,
                                    total_expected,
                                );
                            },
                        )
                    })
                };
                let mut download_res = run_ftp_dl(&session, &mut streamed_bytes);
                if download_res.is_err() && reused && !self.cancel_requested.load(Ordering::SeqCst) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    streamed_bytes = 0;
                    drop(session);
                    match connect_ftp() {
                        Ok(fresh) => {
                            session = fresh;
                            download_res = run_ftp_dl(&session, &mut streamed_bytes);
                        }
                        Err(e) => {
                            item.state = ItemState::Failed;
                            item.error_message = e;
                            self.failed_files.fetch_add(1, Ordering::SeqCst);
                            self.notify_item_status(item);
                            return;
                        }
                    }
                }

                match download_res {
                    Ok(bytes) => {
                        // A cancel that lands after the download is a cancelled run, and a
                        // cancelled Move never deletes the source.
                        if self.transport_result_after_cancel(item, bytes) {
                            self.rollback_streamed_bytes(streamed_bytes);
                            return;
                        }
                        // Never swallow a failed Move source delete: report it as an item warning.
                        if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                            if let Err(error) = session.delete_file(path) {
                                self.warn_item(
                                    item,
                                    format!("the Move source could not be deleted: {error}"),
                                );
                            }
                        }
                        item.bytes_transferred = bytes;
                        item.state = ItemState::Done;
                        let remaining = bytes.saturating_sub(streamed_bytes);
                        if remaining > 0 {
                            self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                            self.record_speed_sample(remaining);
                        }
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(item);
                        self.trigger_progress(false, item_id, &file_name, bytes, bytes);
                        scratch.remote_sessions.ftp.put(pool_key, session);
                    }
                    Err(e) => {
                        self.rollback_streamed_bytes(streamed_bytes);
                        if self.cancel_requested.load(Ordering::SeqCst) {
                            item.state = ItemState::Cancelled;
                            item.error_message = "Transfer cancelled".to_string();
                        } else {
                            item.state = ItemState::Failed;
                            item.error_message = e;
                            self.failed_files.fetch_add(1, Ordering::SeqCst);
                        }
                        self.notify_item_status(item);
                    }
                }
            }
            (_, RemoteEndpoint::Ftp { host, port, user, pass, path, use_ssl }) => {
                let Some(client) = scratch.remote_sessions.ftp_client else {
                    item.state = ItemState::Failed;
                    item.error_message = "FTP initialization failed".to_owned();
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(item);
                    return;
                };
                let pool_key = crate::core::remote::session_pool::FtpPoolKey {
                    host: host.to_ascii_lowercase(),
                    port: *port,
                    user: user.clone(),
                    use_ssl: *use_ssl,
                };
                let connect_ftp = || {
                    client
                        .connect_with_options(
                            host,
                            *port,
                            user.as_deref(),
                            pass.as_deref(),
                            *use_ssl,
                            crate::core::remote::site_connect_options(host, *port, user.as_deref()),
                        )
                        .map_err(|e| format!("FTP connection to {host}:{port} failed: {e}"))
                };
                let (mut session, reused) = match scratch.remote_sessions.ftp.take_or_connect(&pool_key, connect_ftp) {
                    Ok(pair) => pair,
                    Err(e) => {
                        item.state = ItemState::Failed;
                        item.error_message = e;
                        self.failed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(item);
                        return;
                    }
                };

                let item_id = item.id;
                let file_name = get_file_name(&item.source);
                let total_expected = item.size;
                let pause_handle = if self.pause_event.is_valid() {
                    Some(self.pause_event.get())
                } else {
                    None
                };

                let mut streamed_bytes = 0u64;
                let run_ftp_ul = |sess: &crate::core::remote::ftp::FtpSession<'_>, streamed: &mut u64| {
                    let mut progress = |bytes_now| {
                        self.throttle_stream_delta(streamed, bytes_now);
                        self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                    };
                    if ftp_resume_uploads() {
                        sess.resume_upload_streaming(
                            &item.source,
                            path,
                            &self.cancel_requested,
                            pause_handle,
                            &mut progress,
                        )
                    } else {
                        sess.upload_file_streaming(
                            &item.source,
                            path,
                            &self.cancel_requested,
                            pause_handle,
                            &mut progress,
                        )
                    }
                };
                let mut upload_res = run_ftp_ul(&session, &mut streamed_bytes);
                if upload_res.is_err() && reused && !self.cancel_requested.load(Ordering::SeqCst) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    streamed_bytes = 0;
                    drop(session);
                    match connect_ftp() {
                        Ok(fresh) => {
                            session = fresh;
                            upload_res = run_ftp_ul(&session, &mut streamed_bytes);
                        }
                        Err(e) => {
                            item.state = ItemState::Failed;
                            item.error_message = e;
                            self.failed_files.fetch_add(1, Ordering::SeqCst);
                            self.notify_item_status(item);
                            return;
                        }
                    }
                }

                match upload_res {
                    Ok(bytes) => {
                        if !self.finalize_remote_upload_verify(item, options, bytes) {
                            self.rollback_streamed_bytes(streamed_bytes);
                            return;
                        }
                        // Same rule for every transport: cancel-after-success is Cancelled.
                        if self.transport_result_after_cancel(item, bytes) {
                            self.rollback_streamed_bytes(streamed_bytes);
                            return;
                        }
                        if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                            let source_ext = to_extended_path(&item.source);
                            if let Err(error) = secure_delete_file(
                                &source_ext,
                                options.wipe_and_delete,
                                options.nsa_wipe,
                            )
                            .or_else(|e| std::fs::remove_file(&item.source).map_err(|_| e))
                            {
                                self.warn_item(
                                    item,
                                    format!(
                                        "the Move source could not be deleted: {}",
                                        format_error_message(error)
                                    ),
                                );
                            }
                        }
                        item.bytes_transferred = bytes;
                        item.state = ItemState::Done;
                        let remaining = bytes.saturating_sub(streamed_bytes);
                        if remaining > 0 {
                            self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                            self.record_speed_sample(remaining);
                        }
                        self.completed_files.fetch_add(1, Ordering::SeqCst);
                        self.notify_item_status(item);
                        self.trigger_progress(false, item_id, &file_name, bytes, bytes);
                        scratch.remote_sessions.ftp.put(pool_key, session);
                    }
                    Err(e) => {
                        self.rollback_streamed_bytes(streamed_bytes);
                        if self.cancel_requested.load(Ordering::SeqCst) {
                            item.state = ItemState::Cancelled;
                            item.error_message = "Transfer cancelled".to_string();
                        } else {
                            item.state = ItemState::Failed;
                            item.error_message = e;
                            self.failed_files.fetch_add(1, Ordering::SeqCst);
                        }
                        self.notify_item_status(item);
                    }
                }
            }
            (RemoteEndpoint::WebDav { host, port, user, pass, path, use_ssl }, _) => {
                self.execute_webdav_transfer(item, options, host, *port, user.as_deref(), pass.as_deref(), path, *use_ssl, true, scratch);
            }
            (_, RemoteEndpoint::WebDav { host, port, user, pass, path, use_ssl }) => {
                self.execute_webdav_transfer(item, options, host, *port, user.as_deref(), pass.as_deref(), path, *use_ssl, false, scratch);
            }
            (RemoteEndpoint::Sftp { host, port, user, pass, path }, _) => {
                self.execute_sftp_transfer(item, options, host, *port, user.as_deref(), pass.as_deref(), path, true, scratch);
            }
            (_, RemoteEndpoint::Sftp { host, port, user, pass, path }) => {
                self.execute_sftp_transfer(item, options, host, *port, user.as_deref(), pass.as_deref(), path, false, scratch);
            }
            (
                RemoteEndpoint::Nfs3 {
                    host,
                    port,
                    mount_port,
                    export,
                    path,
                    uid,
                    gid,
                },
                _,
            ) => {
                self.execute_nfs_transfer(
                    item, options, host, *port, *mount_port, export, path, *uid, *gid, true, scratch,
                );
            }
            (
                _,
                RemoteEndpoint::Nfs3 {
                    host,
                    port,
                    mount_port,
                    export,
                    path,
                    uid,
                    gid,
                },
            ) => {
                self.execute_nfs_transfer(
                    item, options, host, *port, *mount_port, export, path, *uid, *gid, false, scratch,
                );
            }
            _ => {}
        }
    }

    /// WebDAV/WebDAVS download (`download = true`) or upload for one item.
    #[allow(clippy::too_many_arguments)]
    fn execute_webdav_transfer(
        &self,
        item: &mut JobItem,
        options: &CopyOptions,
        host: &str,
        port: u16,
        user: Option<&str>,
        pass: Option<&str>,
        path: &str,
        use_ssl: bool,
        download: bool,
        scratch: &mut WorkerScratch<'_>,
    ) {
        use crate::core::remote::webdav::WebDavSession;

        let (passive, accept_untrusted) =
            crate::core::remote::site_connect_flags(host, port, user);
        let _ = passive;

        let pool_key = crate::core::remote::session_pool::WebDavPoolKey {
            host: host.to_ascii_lowercase(),
            port,
            user: user.map(str::to_owned),
            use_ssl,
        };
        let connect_dav = || {
            WebDavSession::connect(
                host,
                port,
                use_ssl,
                user,
                pass,
                accept_untrusted,
                "/",
                60,
            )
            .map_err(|e| format!("WebDAV connection to {host}:{port} failed: {e}"))
        };
        let (mut session, reused) = match scratch.remote_sessions.webdav.take_or_connect(&pool_key, connect_dav) {
            Ok(pair) => pair,
            Err(e) => {
                item.state = ItemState::Failed;
                item.error_message = e;
                self.failed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                return;
            }
        };

        let item_id = item.id;
        let file_name = get_file_name(&item.source);
        let total_expected = item.size;
        let pause_handle = if self.pause_event.is_valid() {
            Some(self.pause_event.get())
        } else {
            None
        };

        let mut streamed_bytes = 0u64;
        let mut run_dav_leg = |sess: &WebDavSession, streamed: &mut u64| {
            if download {
                self.run_staged_remote_download(item, options, |staging| {
                    sess.download_file_streaming(
                        path,
                        staging,
                        &self.cancel_requested,
                        pause_handle,
                        |bytes_now| {
                            self.throttle_stream_delta(streamed, bytes_now);
                            self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                        },
                    )
                })
            } else {
                sess.upload_file_streaming(
                    &item.source,
                    path,
                    &self.cancel_requested,
                    pause_handle,
                    |bytes_now| {
                        self.throttle_stream_delta(streamed, bytes_now);
                        self.trigger_progress(false, item_id, &file_name, bytes_now, total_expected);
                    },
                )
            }
        };
        let mut result = run_dav_leg(&session, &mut streamed_bytes);
        if result.is_err() && reused && !self.cancel_requested.load(Ordering::SeqCst) {
            self.rollback_streamed_bytes(streamed_bytes);
            streamed_bytes = 0;
            drop(session);
            match connect_dav() {
                Ok(fresh) => {
                    session = fresh;
                    result = run_dav_leg(&session, &mut streamed_bytes);
                }
                Err(e) => {
                    item.state = ItemState::Failed;
                    item.error_message = e;
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                    self.notify_item_status(item);
                    return;
                }
            }
        }

        match result {
            Ok(bytes) => {
                if !download && !self.finalize_remote_upload_verify(item, options, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    return;
                }
                if self.transport_result_after_cancel(item, bytes) {
                    self.rollback_streamed_bytes(streamed_bytes);
                    return;
                }
                if item.kind == JobKind::Move || options.transfer_mode.is_move() {
                    let deletion = if download {
                        session.delete(path)
                    } else {
                        let source_ext = to_extended_path(&item.source);
                        secure_delete_file(&source_ext, options.wipe_and_delete, options.nsa_wipe)
                            .or_else(|e| std::fs::remove_file(&item.source).map_err(|_| e))
                            .map_err(format_error_message)
                    };
                    if let Err(error) = deletion {
                        self.warn_item(
                            item,
                            format!("the Move source could not be deleted: {error}"),
                        );
                    }
                }
                item.bytes_transferred = bytes;
                item.state = ItemState::Done;
                let remaining = bytes.saturating_sub(streamed_bytes);
                if remaining > 0 {
                    self.completed_bytes.fetch_add(remaining, Ordering::SeqCst);
                    self.record_speed_sample(remaining);
                }
                self.completed_files.fetch_add(1, Ordering::SeqCst);
                self.notify_item_status(item);
                self.trigger_progress(false, item_id, &file_name, bytes, bytes);
                scratch.remote_sessions.webdav.put(pool_key, session);
            }
            Err(e) => {
                self.rollback_streamed_bytes(streamed_bytes);
                if self.cancel_requested.load(Ordering::SeqCst) {
                    item.state = ItemState::Cancelled;
                    item.error_message = "Transfer cancelled".to_string();
                } else {
                    item.state = ItemState::Failed;
                    item.error_message = e;
                    self.failed_files.fetch_add(1, Ordering::SeqCst);
                }
                self.notify_item_status(item);
            }
        }
    }

    fn finalize_directory_moves(&self) {
        let mut pending = {
            let mut guard = self
                .directory_moves
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        if pending.is_empty() {
            return;
        }

        // Deepest paths first so children are removed before their parents.
        pending.sort_by(|left, right| {
            right
                .source
                .encode_utf16()
                .count()
                .cmp(&left.source.encode_utf16().count())
        });

        for mut item in pending {
            if self.cancel_requested.load(Ordering::SeqCst) {
                self.decrement_completed_file();
                item.state = ItemState::Cancelled;
                item.error_message = "Operation cancelled".to_owned();
                self.notify_item_status(&item);
                continue;
            }
            if is_remote_url(&item.source) {
                // A remote directory `Move` source is removed through its transport, never
                // through Win32: an sftp://, ftp:// or webdav:// URL must not reach a file API.
                let endpoint = RemoteEndpoint::parse(&item.source);
                match self.remove_remote_directory_path(&endpoint) {
                    Ok(()) => continue,
                    Err(error) => {
                        self.decrement_completed_file();
                        self.failed_files.fetch_add(1, Ordering::SeqCst);
                        item.state = ItemState::Failed;
                        item.error_message = format!(
                            "Remote source directory could not be removed after the move: {}",
                            error
                        );
                        self.notify_item_status(&item);
                        continue;
                    }
                }
            }
            let extended = to_extended_path(&item.source);
            let wide = to_wide(&extended);
            // SAFETY: the path is NUL-terminated.
            let attributes = unsafe { GetFileAttributesW(wide_ptr(&wide)) };
            if attributes != INVALID_FILE_ATTRIBUTES
                && (attributes & FILE_ATTRIBUTE_READONLY.0) != 0
            {
                // SAFETY: the path and attribute mask are valid.
                let _ = unsafe {
                    SetFileAttributesW(
                        wide_ptr(&wide),
                        FILE_FLAGS_AND_ATTRIBUTES(attributes & !FILE_ATTRIBUTE_READONLY.0),
                    )
                };
            }

            // SAFETY: the path is NUL-terminated.
            if unsafe { RemoveDirectoryW(wide_ptr(&wide)) }.is_ok() {
                continue;
            }
            let remove_error = last_error_code();
            if remove_error == ERROR_FILE_NOT_FOUND.0 || remove_error == ERROR_PATH_NOT_FOUND.0 {
                continue; // Already gone; the move did happen.
            }

            // A cancel in progress may abort RemoveDirectoryW: a cancelled directory Move.
            if self.cancel_requested.load(Ordering::SeqCst)
                || remove_error == ERROR_OPERATION_ABORTED.0
            {
                self.decrement_completed_file();
                item.state = ItemState::Cancelled;
                item.error_code = remove_error;
                item.error_message = "Operation cancelled".to_owned();
                self.notify_item_status(&item);
                continue;
            }

            // The source directory is still there, so the Move did not happen (P2-28).
            self.decrement_completed_file();
            self.failed_files.fetch_add(1, Ordering::SeqCst);
            item.state = ItemState::Failed;
            item.error_code = remove_error;
            item.error_message = format!(
                "Source directory could not be removed after the move: {}",
                format_error_message(remove_error)
            );
            self.notify_item_status(&item);
        }
    }

    fn decrement_completed_file(&self) {
        let _ = self
            .completed_files
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                value.checked_sub(1)
            });
    }

    fn mark_queued_items_cancelled(&self) {
        let dropped = self.queue.drain();
        for mut item in dropped {
            item.state = ItemState::Cancelled;
            self.notify_item_status(&item);
        }
    }

    /// Queued items not reached because a failure stopped the run (NonStop off).
    fn mark_queued_items_skipped(&self) {
        let dropped = self.queue.drain();
        for mut item in dropped {
            item.state = ItemState::Skipped;
            self.skipped_files.fetch_add(1, Ordering::SeqCst);
            self.notify_item_status(&item);
        }
    }

    fn finalize_sync_deletions(&self, is_pre_copy: bool) {
        let options = self.options_snapshot();
        // The prune is destructive: it only runs for a non-dry-run that the user confirmed.
        if options.dry_run || !options.sync_delete_confirmed {
            return;
        }
        // Data-safety guard (`DS-2`): never prune destination orphans if cancelled, if the scan
        // reported unreadable/partial folders, or if a post-copy sync run had failures or halted
        // on error (prevents SMB disconnects or Access Denied from wiping existing backups!).
        if self.cancel_requested.load(Ordering::SeqCst) {
            return;
        }
        if options.scan_had_issues {
            crate::platform::console::log_event(
                "Engine",
                "Sync orphan pruning skipped: source scan encountered issues; refusing to delete \
                 destination files based on an incomplete source listing.",
            );
            return;
        }
        if !is_pre_copy
            && (self.stop_on_error.load(Ordering::SeqCst)
                || self.failed_files.load(Ordering::SeqCst) > 0)
        {
            crate::platform::console::log_event(
                "Engine",
                "Sync orphan pruning skipped because one or more items failed during transfer.",
            );
            return;
        }
        let items = {
            let mut guard = self
                .sync_items
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        if items.is_empty() || self.cancel_requested.load(Ordering::SeqCst) {
            return;
        }

        // Key expected files and directories case-insensitively without extended-path prefix so
        // NTFS case preservation (e.g. `Report.TXT` vs `report.txt`) can never misclassify a just-
        // copied file as an orphan and delete it.
        let mut expected_files = HashSet::new();
        let mut expected_dirs = HashSet::new();
        let mut dest_roots: Vec<String> = Vec::new();
        let mut dest_root_keys = HashSet::new();
        let mut skipped_remote_prune = false;

        for item in &items {
            if is_remote_url(&item.destination) {
                skipped_remote_prune = true;
                continue;
            }
            let norm = crate::core::path_utils::normalize_path(&item.destination, false);
            let key = canonical_path_key(&norm);
            if item.is_directory {
                expected_dirs.insert(key.clone());
                // Only a *directory* item names a destination tree this run owns. A file item's
                // parent is merely where that one file lands, so adding it here made a single-file
                // Sync sweep every orphan in its destination folder (t9 finding).
                if dest_root_keys.insert(key) {
                    dest_roots.push(norm);
                }
            } else {
                expected_files.insert(key);
                let parent = get_parent_directory(&norm);
                if !parent.is_empty() {
                    expected_dirs.insert(canonical_path_key(&parent));
                }
            }
        }
        if skipped_remote_prune {
            crate::platform::console::log_event(
                "Engine",
                "Sync orphan pruning is not performed on remote destinations (FTP/SFTP/WebDAV/NFS); \
                 only new/updated items were synchronized.",
            );
        }

        dest_roots.sort_by_key(|r| r.len());
        let mut top_roots: Vec<String> = Vec::with_capacity(dest_roots.len());
        let mut top_root_keys: Vec<String> = Vec::with_capacity(dest_roots.len());
        for root in dest_roots {
            let key = canonical_path_key(&root);
            let has_ancestor = top_root_keys.iter().any(|anc| {
                key == *anc
                    || (key.len() > anc.len()
                        && key.starts_with(anc.as_str())
                        && matches!(key.as_bytes().get(anc.len()), Some(b'\\' | b'/')))
            });
            if !has_ancestor {
                top_root_keys.push(key);
                top_roots.push(root);
            }
        }

        for root in top_roots {
            if self.cancel_requested.load(Ordering::SeqCst) {
                return;
            }
            if is_remote_url(&root) || !directory_exists(&root) {
                continue;
            }
            let mut dest_scanned = Vec::new();
            let mut scan_id = 0u64;
            let mut scan_issues = Vec::new();
            // `large_fetch` is honoured for the engine's own directory enumeration (sync delete).
            let _ = crate::core::path_utils::scan_directory_with_policy_and_progress_large_fetch(
                &root,
                "",
                JobKind::Copy,
                SymlinkPolicy::Skip,
                &mut dest_scanned,
                &mut scan_id,
                Some(&self.cancel_requested),
                &mut scan_issues,
                None,
                options.large_fetch,
            );

            // Delete orphan files (respecting `options.sync_filter` so excluded files are NEVER deleted!).
            for orphan in &dest_scanned {
                if self.cancel_requested.load(Ordering::SeqCst) {
                    return;
                }
                let norm = crate::core::path_utils::normalize_path(&orphan.source, false);
                if !orphan.is_directory {
                    if let Some(ref filter) = options.sync_filter {
                        if !filter.should_include_relative(orphan, &root) {
                            continue;
                        }
                    }
                    if !expected_files.contains(&canonical_path_key(&norm)) {
                        let extended = to_extended_path(&norm);
                        let _ = secure_delete_file_cancellable(
                            &extended,
                            options.wipe_and_delete,
                            options.nsa_wipe,
                            Some(&self.cancel_requested),
                        );
                    }
                }
            }
            // Delete orphan directories (leaves first)
            for orphan in dest_scanned.iter().rev() {
                if self.cancel_requested.load(Ordering::SeqCst) {
                    return;
                }
                let norm = crate::core::path_utils::normalize_path(&orphan.source, false);
                if orphan.is_directory {
                    if let Some(ref filter) = options.sync_filter {
                        if !filter.should_include_relative(orphan, &root) {
                            continue;
                        }
                    }
                    if !expected_dirs.contains(&canonical_path_key(&norm)) {
                        let extended = to_extended_path(&norm);
                        let wide = to_wide(&extended);
                        let _ = unsafe { RemoveDirectoryW(wide_ptr(&wide)) };
                    }
                }
            }
        }
    }

    fn commit_completion(&self) {
        if self.completion_committed.swap(true, Ordering::SeqCst) {
            return;
        }
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
        self.is_running.store(false, Ordering::SeqCst);
        self.vss_manager.clear();
        if !self.stop_on_error.load(Ordering::SeqCst) {
            self.finalize_directory_moves();
        }
        self.finalize_sync_deletions(false);
        if self.has_transfer_log.swap(false, Ordering::AcqRel) {
            // The terminal state must not become visible before buffered log entries are on disk.
            // Dropping the per-run writer flushes it and releases the log file.
            let mut writer = self.transfer_log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            drop(writer.take());
        }
        if let Ok(mut log) = self.undo_log.lock() {
            if let Some(mut log) = log.take() {
                log.flush();
            }
        }

        if self.cancel_requested.load(Ordering::SeqCst) {
            self.mark_queued_items_cancelled();
            self.state_machine.transition_to(EngineState::Cancelled);
        } else if self.stop_on_error.load(Ordering::SeqCst) {
            // NonStop off: everything still queued was skipped after the first failure.
            self.mark_queued_items_skipped();
            self.state_machine.transition_to(EngineState::Failed);
        } else if self.failed_files.load(Ordering::SeqCst) > 0
            && self.completed_files.load(Ordering::SeqCst) == 0
        {
            self.state_machine.transition_to(EngineState::Failed);
        } else {
            self.state_machine.transition_to(EngineState::Completed);
            // Clean completion with zero failures: remove the crash-safe resume journal.
            if self.failed_files.load(Ordering::SeqCst) == 0 {
                if let Ok(mut guard) = self.resume_journal.lock() {
                    if let Some(journal) = guard.take() {
                        let _ = journal.finish_and_remove();
                    }
                }
                self.has_resume_journal.store(false, Ordering::Release);
            }
        }

        crate::platform::console::log_event(
            "ENGINE",
            &format!(
                "Transfer finished: completed={} files ({} bytes), failed={}, skipped={}",
                self.completed_files.load(Ordering::SeqCst),
                self.completed_bytes.load(Ordering::SeqCst),
                self.failed_files.load(Ordering::SeqCst),
                self.skipped_files.load(Ordering::SeqCst),
            ),
        );

        self.trigger_progress(true, 0, "", 0, 0);
    }

    fn reset_for_start(&self, items: &[JobItem]) {
        // Bump generation before opening a new run so any leftover cancel-sweep thread exits.
        self.run_generation.fetch_add(1, Ordering::SeqCst);
        // clear() resets a previous cancel/shutdown/seal (P0-1).
        self.queue.clear();
        self.completion_committed.store(false, Ordering::SeqCst);
        self.parent_dir_cache.clear();
        self.directory_moves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.worker_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.leaf_directory_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.streamed_hashes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.volume_probe_cache.clear();
        self.vss_manager.clear();

        self.total_files.store(items.len() as u64, Ordering::SeqCst);
        self.completed_files.store(0, Ordering::SeqCst);
        self.failed_files.store(0, Ordering::SeqCst);
        self.skipped_files.store(0, Ordering::SeqCst);
        self.skipped_bytes.store(0, Ordering::SeqCst);
        self.completed_bytes.store(0, Ordering::SeqCst);
        let total_bytes: u64 = items.iter().map(|item| item.size).sum();
        self.total_bytes.store(total_bytes, Ordering::SeqCst);

        self.speed_samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .ema_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = EmaSpeedState::default();
        self.pending_speed_bytes.store(0, Ordering::Relaxed);
        self.last_speed_flush_ns
            .store(-SPEED_SAMPLE_COALESCE_NS, Ordering::Relaxed);
        self.last_progress_report_ns
            .store(-PROGRESS_THROTTLE_NS, Ordering::Relaxed);
        self.reporting_progress.store(false, Ordering::SeqCst);
    }

    fn compute_leaf_directories(&self, items: &[JobItem]) {
        let mut directory_ids_by_key: HashMap<String, u64> = HashMap::new();
        for item in items {
            if item.is_directory {
                directory_ids_by_key.insert(canonical_path_key(&item.source), item.id);
            }
        }

        let mut non_leaf_directory_ids: HashSet<u64> = HashSet::new();
        for item in items {
            let key = canonical_path_key(&item.source);
            let mut separator = key.rfind(|character| character == '\\' || character == '/');
            while let Some(position) = separator {
                if position == 0 {
                    break;
                }
                let parent_key = &key[..position];
                if let Some(found) = directory_ids_by_key.get(parent_key) {
                    non_leaf_directory_ids.insert(*found);
                }
                separator = parent_key.rfind(|character| character == '\\' || character == '/');
            }
        }

        let mut leaf_ids = self
            .leaf_directory_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        leaf_ids.clear();
        for (_, id) in directory_ids_by_key.iter() {
            if !non_leaf_directory_ids.contains(id) {
                leaf_ids.insert(*id);
            }
        }
    }
}

/// CopyEngine ??owning facade over the shared engine state.
pub struct CopyEngine {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    worker_ids: Vec<ThreadId>,
}

impl CopyEngine {
    /// Creates an idle engine with valid pause and start-gate events.
    pub fn new() -> Self {
        let pause_event = create_manual_reset_event(true);
        let start_gate_event = create_manual_reset_event(false);
        Self {
            shared: Arc::new(Shared {
                queue: JobQueue::new(),
                state_machine: StateMachineHarness::new(),
                pause_event,
                start_gate_event,
                start_gate_open: AtomicBool::new(false),
                cancel_requested: AtomicBool::new(false),
                run_generation: AtomicU64::new(0),
                non_stop_mode: AtomicBool::new(false),
                stop_on_error: AtomicBool::new(false),
                is_paused: AtomicBool::new(false),
                is_running: AtomicBool::new(false),
                completion_committed: AtomicBool::new(false),
                cancel_sweep_active: AtomicBool::new(false),
                active_workers: AtomicI32::new(0),
                completion_pending: AtomicI32::new(0),
                total_files: AtomicU64::new(0),
                completed_files: AtomicU64::new(0),
                failed_files: AtomicU64::new(0),
                skipped_files: AtomicU64::new(0),
                skipped_bytes: AtomicU64::new(0),
                worker_count_total: std::sync::atomic::AtomicUsize::new(0),
                small_file_turbo: AtomicBool::new(false),
                total_bytes: AtomicU64::new(0),
                completed_bytes: AtomicU64::new(0),
                options: Mutex::new(CopyOptions::default()),
                worker_handles: Mutex::new(Vec::new()),
                completion_mutex: Mutex::new(()),
                completion_cv: Condvar::new(),
                directory_moves: Mutex::new(Vec::new()),
                sync_items: Mutex::new(Vec::new()),
                leaf_directory_ids: Mutex::new(HashSet::new()),
                parent_dir_cache: ParentDirCache::new(),
                speed_samples: Mutex::new(VecDeque::new()),
                ema_state: Mutex::new(EmaSpeedState::default()),
                pending_speed_bytes: AtomicU64::new(0),
                last_speed_flush_ns: AtomicI64::new(-SPEED_SAMPLE_COALESCE_NS),
                callbacks: Mutex::new(Callbacks::default()),
                has_item_status_callback: AtomicBool::new(false),
                reporting_progress: AtomicBool::new(false),
                last_progress_report_ns: AtomicI64::new(0),
                clock_origin: Instant::now(),
                hardlink_map: Mutex::new(std::collections::HashMap::new()),
                hardlink_cv: Condvar::new(),
                streamed_hashes: Mutex::new(HashMap::new()),
                last_verified_hashes: Mutex::new(HashMap::new()),
                overwritten_item_ids: Mutex::new(HashSet::new()),
                preflight_pending: AtomicBool::new(false),
                preflight_claimed: AtomicBool::new(false),
                preflight_done_mutex: Mutex::new(true),
                preflight_done_cv: Condvar::new(),
                estimate_roots: Mutex::new(Vec::new()),
                transfer_log: Mutex::new(None),
                has_transfer_log: AtomicBool::new(false),
                resume_journal: Mutex::new(None),
                has_resume_journal: AtomicBool::new(false),
                undo_log: Mutex::new(None),
                undo_recording_enabled: AtomicBool::new(false),
                rate_limiter: Arc::new(crate::core::rate_limiter::TokenBucketRateLimiter::new(0)),
                drive_queue_locks: RwLock::new(HashMap::new()),
                volume_probe_cache: VolumeProbeCache::new(),
                vss_manager: crate::platform::vss::VssSnapshotManager::new(),
                #[cfg(test)]
                test_pause_on_next_progress: AtomicBool::new(false),
                #[cfg(test)]
                test_cancel_on_next_progress: AtomicBool::new(false),
            }),
            workers: Vec::new(),
            worker_ids: Vec::new(),
        }
    }

    /// Enqueues `items` and starts the worker pool with `options`.
    ///
    /// Returns false when the options are invalid, the item list is empty, or the worker pool
    /// could not be created. A failed start leaves the engine reusable (Idle).
    ///
    /// Port of `CopyEngine::Start`.
    pub fn start(&mut self, items: &[JobItem], options: &CopyOptions) -> bool {
        self.start_internal(items, options, false)
    }

    /// Start an unsealed copy. Drop without finish is a scan failure, never a successful run.
    pub fn start_streaming(&mut self, options: &CopyOptions, memory_limit: usize) -> Option<JobProducer<'_>> {
        if options.dry_run || options.estimate_mode || options.resume_journal_path.is_some()
            || !matches!(options.transfer_mode, TransferMode::DiffSizeDate | TransferMode::DiffNoOverwrite |
                TransferMode::DiffNewer | TransferMode::CopyOverwrite)
            || memory_limit < 4096 || !self.start_internal(&[], options, true) {
            return None;
        }
        Some(JobProducer { shared: &self.shared, memory_limit, largest: 1, finished: false, next_id: 0 })
    }

    fn start_internal(&mut self, items: &[JobItem], options: &CopyOptions, streaming: bool) -> bool {
        if (!streaming && items.is_empty()) || self.shared.is_running.load(Ordering::SeqCst) {
            return false;
        }
        if !self.shared.pause_event.is_valid() || !self.shared.start_gate_event.is_valid() {
            return false;
        }
        if !self.join_workers() {
            return false;
        }

        if !streaming && !options.transfer_mode.is_delete() && !options.transfer_mode.is_verify() {
            let allow_exact_dup = matches!(
                options.transfer_mode,
                TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
            ) || matches!(
                options.conflict,
                crate::core::types::ConflictPolicy::Skip
                    | crate::core::types::ConflictPolicy::Rename
                    | crate::core::types::ConflictPolicy::Ask
            );
            if let Err(problem) = validate_destination_projection(items, allow_exact_dup) {
                record_failure_detail("", &problem);
                return false;
            }
        }

        self.shared.state_machine.reset();
        let effective_limit = match (&options.bandwidth_schedule, options.speed_limit_bytes_per_sec) {
            (Some(sched), 0) => sched.effective_limit_now(),
            (Some(sched), fixed) => {
                let s = sched.effective_limit_now();
                if s == 0 { fixed } else { fixed.min(s) }
            }
            (None, fixed) => fixed,
        };
        self.shared.rate_limiter.set_limit_bps(effective_limit);
        self.shared.rate_limiter.reset();
        self.shared.cancel_requested.store(false, Ordering::SeqCst);
        self.shared.non_stop_mode.store(options.non_stop, Ordering::SeqCst);
        self.shared.stop_on_error.store(false, Ordering::SeqCst);
        self.shared.is_paused.store(false, Ordering::SeqCst);
        // Reap crash-left relay staging files (`.part`) before a new run. Once per process is
        // enough; the age threshold keeps a concurrent transfer's live staging file intact.
        static STAGING_SWEEP: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        STAGING_SWEEP.get_or_init(|| {
            let _ = crate::core::relay::reap_stale_staging_files(
                &crate::core::relay::relay_staging_directory(),
                crate::core::relay::STAGING_REAP_MIN_AGE,
            );
        });
        if self.shared.pause_event.is_valid() {
            let _ = unsafe { SetEvent(self.shared.pause_event.get()) };
        }

        // Feature #1 (Crash-Safe Resume Journal): if configured, load any prior checkpoints and
        // skip already-completed items whose destination still matches on disk. Never activate
        // resume journals for read-only VerifyOnly, destructive DeleteAll, or dry_run (`DS-9`).
        let journal_eligible = !options.dry_run
            && !options.transfer_mode.is_verify()
            && !options.transfer_mode.is_delete();
        let filtered_items: Vec<JobItem>;
        let active_items: &[JobItem] = if journal_eligible {
            if let Some(ref journal_path) = options.resume_journal_path {
                if !journal_path.trim().is_empty() {
                    match crate::core::journal::ResumeJournal::open_or_create(journal_path) {
                        Ok(journal) => {
                            let (remaining, skipped_from_journal) = journal.filter_remaining(items);
                            filtered_items = remaining;
                            if filtered_items.is_empty() {
                                // Every item in this run was already completed in a prior session.
                                self.shared.reset_for_start(items);
                                self.shared
                                    .skipped_files
                                    .store(skipped_from_journal as u64, Ordering::SeqCst);
                                let _ = journal.finish_and_remove();
                                self.shared.state_machine.transition_to(EngineState::Completed);
                                self.shared.trigger_progress(true, 0, "", 0, 0);
                                return true;
                            }
                            *self
                                .shared
                                .resume_journal
                                .lock()
                                .unwrap_or_else(|p| p.into_inner()) = Some(journal);
                            self.shared
                                .has_resume_journal
                                .store(true, Ordering::Release);
                            &filtered_items
                        }
                        Err(_) => {
                            self.shared
                                .has_resume_journal
                                .store(false, Ordering::Release);
                            items
                        }
                    }
                } else {
                    self.shared
                        .has_resume_journal
                        .store(false, Ordering::Release);
                    items
                }
            } else {
                *self
                    .shared
                    .resume_journal
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = None;
                self.shared
                    .has_resume_journal
                    .store(false, Ordering::Release);
                items
            }
        } else {
            *self
                .shared
                .resume_journal
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            self.shared
                .has_resume_journal
                .store(false, Ordering::Release);
            items
        };

        // Feature #5 (Undo / Rollback Transaction Log): only create/truncate the undo log when the
        // run can actually produce undoable operations — never clobber a prior run's Undo log on
        // `dry_run`, `VerifyOnly`, or `DeleteAll` (`DS-9`).
        let undo_eligible = !options.dry_run
            && !options.transfer_mode.is_verify()
            && !options.transfer_mode.is_delete();
        let undo_log = if undo_eligible {
            options
                .undo_log_path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .and_then(|p| crate::core::undo::UndoLog::create(p).ok())
        } else {
            None
        };
        let undo_active = undo_log.is_some();
        *self
            .shared
            .undo_log
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = undo_log;
        self.shared
            .undo_recording_enabled
            .store(undo_active, Ordering::Release);

        self.shared.reset_for_start(active_items);
        if let Ok(mut guard) = self.shared.last_verified_hashes.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.shared.overwritten_item_ids.lock() {
            guard.clear();
        }
        // Only probe distinct volume roots once (avoiding O(N) SMB queries on the UI thread).
        if let Some(first) = active_items.first() {
            let _ = self.shared.volume_probe_cache.facts_for(&first.source);
            let _ = self.shared.volume_probe_cache.facts_for(&first.destination);
        }
        *self
            .shared
            .options
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = options.clone();
        // UI-free file log writer: honours file_log_enabled/error_log/log_path/verbosity/history.
        let log_config = crate::core::transfer_log::TransferLogConfig::from_options(options);
        let opened_log = crate::core::transfer_log::TransferLog::open(log_config);
        self.shared
            .has_transfer_log
            .store(opened_log.is_some(), Ordering::Release);
        *self
            .shared
            .transfer_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = opened_log;
        // Prepare `estimate_mode` roots and defer BOTH `estimate_paths()` and `sync_delete_first`
        // to the worker pre-flight phase so `CopyEngine::start()` returns immediately without
        // blocking the UI thread (`HZ-2`, `HZ-3`).
        let mut preflight_roots: Vec<String> = Vec::new();
        if options.estimate_mode {
            let mut dir_keys: HashSet<String> = HashSet::new();
            for item in items {
                if item.is_directory && !is_remote_url(&item.source) {
                    dir_keys.insert(canonical_path_key(&item.source));
                }
            }
            let mut seen_roots: HashSet<String> = HashSet::new();
            for item in items {
                if is_remote_url(&item.source) {
                    continue;
                }
                let key = canonical_path_key(&item.source);
                let mut covered = false;
                let mut sep = key.rfind('\\');
                while let Some(pos) = sep {
                    if pos == 0 {
                        break;
                    }
                    let ancestor = &key[..pos];
                    if dir_keys.contains(ancestor) {
                        covered = true;
                        break;
                    }
                    sep = ancestor.rfind('\\');
                }
                if !covered && seen_roots.insert(key) {
                    preflight_roots.push(item.source.clone());
                }
            }
        }
        let needs_sync_delete_first =
            options.transfer_mode.is_sync() && options.sync_delete_first && !options.dry_run;
        let needs_preflight = !preflight_roots.is_empty() || needs_sync_delete_first;
        if let Ok(mut guard) = self.shared.estimate_roots.lock() {
            *guard = preflight_roots;
        }
        {
            let mut done = self
                .shared
                .preflight_done_mutex
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *done = !needs_preflight;
        }
        self.shared
            .preflight_claimed
            .store(false, Ordering::Release);
        self.shared
            .preflight_pending
            .store(needs_preflight, Ordering::Release);

        self.shared.compute_leaf_directories(items);
        self.shared
            .drive_queue_locks
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        {
            let mut sync_guard = self.shared.sync_items.lock().unwrap_or_else(|p| p.into_inner());
            sync_guard.clear();
            if options.transfer_mode.is_sync() {
                sync_guard.extend_from_slice(items);
            }
        }

        let small_file_turbo = is_small_file_batch(active_items, options.small_file_bytes as u64);
        self.shared
            .small_file_turbo
            .store(small_file_turbo, Ordering::Relaxed);
        let worker_count = if streaming {
            let stream_cap = if small_file_turbo { 16 } else { 8 };
            options.effective_workers().clamp(1, stream_cap)
        } else {
            compute_bounded_worker_count_with(active_items, options, |path| {
                (
                    self.shared.volume_probe_cache.disk_queue_key(path),
                    self.shared.volume_probe_cache.facts_for(path),
                )
            })
        };
        self.shared
            .worker_count_total
            .store(worker_count, Ordering::Relaxed);

        crate::platform::console::log_event(
            "ENGINE",
            &format!(
                "Transfer started: items={}, mode={:?}, workers={} (requested={}), verify={} ({}), compute={}",
                active_items.len(),
                options.transfer_mode,
                worker_count,
                options.workers,
                options.verify,
                options.hash_algo.key(),
                crate::platform::gpu_compute::compute_mode().as_str(),
            ),
        );

        // Note: `prevent_sleep` sets `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
        // on each worker thread inside `worker_thread_loop` and clears it on worker exit, so the
        // owner/UI thread never leaks an `ES_SYSTEM_REQUIRED` state after the run completes.
        self.shared
            .hardlink_map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();

        let mut scheduled_items = active_items.to_vec();
        if let Some(first) = scheduled_items.first().filter(|_| worker_count > 1) {
            let src_facts = self.shared.volume_probe_cache.facts_for(&first.source);
            let dst_facts = self.shared.volume_probe_cache.facts_for(&first.destination);
            let batch_media = if options.enhanced_media && src_facts.is_cdrom {
                BatchMediaKind::Optical
            } else { classify_batch_media(&src_facts, &dst_facts) };
            schedule_mixed_batch_for_media(
                &mut scheduled_items,
                batch_media,
                options.small_file_bytes as u64,
            );
        }
        self.shared.queue.push_owned(scheduled_items);
        if !streaming { self.shared.queue.seal(); }

        // Two-phase start: keep the gate closed until every worker thread exists.
        self.shared.start_gate_open.store(false, Ordering::Release);
        if self.shared.start_gate_event.is_valid() {
            let _ = unsafe { ResetEvent(self.shared.start_gate_event.get()) };
        }

        self.shared.state_machine.transition_to(EngineState::Queued);
        self.shared
            .active_workers
            .store(worker_count as i32, Ordering::SeqCst);
        self.shared.is_running.store(true, Ordering::SeqCst);

        let mut launch_failed = false;
        for _ in 0..worker_count {
            let shared = Arc::clone(&self.shared);
            match thread::Builder::new()
                .name("supercopy-worker".to_owned())
                .spawn(move || worker_thread_loop(shared))
            {
                Ok(handle) => {
                    self.worker_ids.push(handle.thread().id());
                    self.workers.push(handle);
                }
                Err(_) => {
                    launch_failed = true;
                    break;
                }
            }
        }

        if launch_failed {
            self.rollback_failed_start();
            return false;
        }

        // The pool is complete and the queue is sealed: publish Copying, then open the gate.
        self.shared
            .state_machine
            .transition_to(EngineState::Copying);
        self.shared.start_gate_open.store(true, Ordering::Release);
        if self.shared.start_gate_event.is_valid() {
            let _ = unsafe { SetEvent(self.shared.start_gate_event.get()) };
        }

        self.shared.trigger_progress(true, 0, "", 0, 0);
        true
    }

    /// Pauses every worker before its next chunk.
    ///
    /// Port of `CopyEngine::Pause`.
    pub fn pause(&self) {
        crate::platform::console::log_event("ENGINE", "Transfer paused by user.");
        self.shared.pause_internal();
    }

    /// Resumes paused workers.
    ///
    /// Port of `CopyEngine::Resume`.
    pub fn resume(&self) {
        crate::platform::console::log_event("ENGINE", "Transfer resumed by user.");
        self.shared.resume_internal();
    }

    /// Updates the global speed cap live (bytes/sec; `0` = unlimited) for in-flight workers.
    pub fn set_speed_limit(&self, bytes_per_sec: u64) {
        crate::platform::console::log_event(
            "ENGINE",
            &format!("Speed limit updated: {} bytes/sec", bytes_per_sec),
        );
        self.shared.rate_limiter.set_limit_bps(bytes_per_sec);
        if let Ok(mut opts) = self.shared.options.lock() {
            opts.speed_limit_bytes_per_sec = bytes_per_sec;
        }
    }

    /// Returns the active global speed cap in bytes/sec (`0` = unlimited).
    pub fn speed_limit(&self) -> u64 {
        self.shared.rate_limiter.limit_bps()
    }

    /// Returns a handle to the shared live rate limiter.
    pub fn rate_limiter(&self) -> Arc<crate::core::rate_limiter::TokenBucketRateLimiter> {
        Arc::clone(&self.shared.rate_limiter)
    }

    /// Requests cancellation and aborts in-flight synchronous I/O.
    ///
    /// Port of `CopyEngine::Cancel`.
    pub fn cancel(&self) {
        crate::platform::console::log_event("ENGINE", "Transfer cancellation requested.");
        self.shared.cancel();
        self.shared.spawn_cancel_sweep();
    }

    /// Blocking join of every worker (owner/UI thread only).
    ///
    /// Port of `CopyEngine::Wait`.
    pub fn wait(&mut self) {
        if !self.join_workers_with_cancel_sweep() {
            // Called from a worker callback: not all workers could be joined, so do not commit a
            // terminal state here (P2-29).
            return;
        }
        self.shared.commit_completion();
    }

    /// Joins every worker up to `timeout`; returns false on timeout (the run stays alive, so the
    /// caller must cancel and call `wait`/`wait_for` again).
    ///
    /// Port of `CopyEngine::WaitFor`.
    pub fn wait_for(&mut self, timeout: Duration) -> bool {
        if self.is_worker_thread() {
            return false;
        }

        let deadline = Instant::now() + timeout;
        while self.shared.active_workers.load(Ordering::SeqCst) != 0
            || self.shared.completion_pending.load(Ordering::SeqCst) != 0
        {
            if self.shared.cancel_requested.load(Ordering::SeqCst) {
                self.shared.abort_in_flight_io();
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            let slice = remaining.min(Duration::from_millis(50));
            let guard = self
                .shared
                .completion_mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = self
                .shared
                .completion_cv
                .wait_timeout(guard, slice)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        if !self.join_workers_with_cancel_sweep() {
            return false;
        }
        self.shared.commit_completion();
        true
    }

    /// True while workers exist for a run.
    pub fn is_running(&self) -> bool {
        self.shared.is_running.load(Ordering::SeqCst)
    }

    /// True while the engine is paused.
    pub fn is_paused(&self) -> bool {
        self.shared.is_paused.load(Ordering::SeqCst)
    }

    /// True once cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.shared.cancel_requested.load(Ordering::SeqCst)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> EngineState {
        self.shared.state_machine.current_state()
    }

    /// Snapshot of the aggregate progress counters.
    pub fn progress(&self) -> CopyProgress {
        self.shared.progress()
    }

    /// Installs (or clears) the throttled progress callback.
    pub fn set_progress_callback(&mut self, callback: Option<ProgressCallback>) {
        self.shared.lock_callbacks().progress = callback;
    }

    /// Installs (or clears) the per-item status callback.
    pub fn set_item_status_callback(&mut self, callback: Option<ItemStatusCallback>) {
        self.shared
            .has_item_status_callback
            .store(callback.is_some(), Ordering::Release);
        self.shared.lock_callbacks().item_status = callback;
    }

    /// Enables verified local versions for overwrites. The callback runs on a worker.
    pub fn set_history_consent(&mut self, callback: Option<HistoryConsent>) {
        self.shared.lock_callbacks().history = callback;
    }

    /// Installs (or clears) the conflict callback (required for [`ConflictPolicy::Ask`]).
    pub fn set_conflict_callback(&mut self, callback: Option<ConflictCallback>) {
        self.shared.lock_callbacks().conflict = callback;
    }

    /// Installs (or clears) the engine state transition callback. The callback is wrapped so a
    /// panic can never escape into the engine (port of `SetStateChangeCallback`'s safe wrapper).
    pub fn set_state_change_callback(&mut self, callback: Option<StateChangeCallback>) {
        match callback {
            None => self.shared.state_machine.set_state_change_callback(None),
            Some(callback) => {
                let safe_callback: StateChangeCallback = Arc::new(move |old_state, new_state| {
                    let _ = catch_unwind(AssertUnwindSafe(|| callback(old_state, new_state)));
                });
                self.shared
                    .state_machine
                    .set_state_change_callback(Some(safe_callback));
            }
        }
    }

    /// Test-only: requests Pause from the first streaming chunk (deterministic barrier).
    #[cfg(test)]
    pub(crate) fn arm_test_pause_on_progress(&mut self) {
        self.shared
            .test_pause_on_next_progress
            .store(true, Ordering::SeqCst);
    }

    /// Test-only: requests Cancel from the first streaming chunk (deterministic barrier).
    #[cfg(test)]
    pub(crate) fn arm_test_cancel_on_progress(&mut self) {
        self.shared
            .test_cancel_on_next_progress
            .store(true, Ordering::SeqCst);
    }

    fn is_worker_thread(&self) -> bool {
        let current = thread::current().id();
        self.worker_ids.contains(&current)
    }

    fn join_workers(&mut self) -> bool {
        // A callback invoked on a worker thread must never join itself (P2-5/P2-29).
        if self.is_worker_thread() {
            return false;
        }
        let workers = std::mem::take(&mut self.workers);
        self.worker_ids.clear();
        for worker in workers {
            let _ = worker.join();
        }
        true
    }

    fn join_workers_with_cancel_sweep(&mut self) -> bool {
        if self.is_worker_thread() {
            return false;
        }
        if self.shared.cancel_requested.load(Ordering::SeqCst) {
            // Keep aborting synchronous I/O while any worker is alive, including the completion
            // phase so a hung RemoveDirectoryW stays abortable (P2-23/P2-41).
            while self.shared.active_workers.load(Ordering::SeqCst) > 0
                || self.shared.completion_pending.load(Ordering::SeqCst) > 0
            {
                self.shared.abort_in_flight_io();
                let guard = self
                    .shared
                    .completion_mutex
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = self
                    .shared
                    .completion_cv
                    .wait_timeout(guard, Duration::from_millis(50))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
        self.join_workers()
    }

    fn rollback_failed_start(&mut self) {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
        // Open the start gate in ABORT mode: workers that are still waiting for the full pool
        // exit without touching the queue, callbacks or counters (P2-39/P2-40).
        self.shared.start_gate_open.store(false, Ordering::Release);
        if self.shared.start_gate_event.is_valid() {
            let _ = unsafe { SetEvent(self.shared.start_gate_event.get()) };
        }
        self.shared.cancel_requested.store(true, Ordering::SeqCst);
        if self.shared.pause_event.is_valid() {
            let _ = unsafe { SetEvent(self.shared.pause_event.get()) };
        }
        self.shared.queue.shutdown();
        self.shared.abort_in_flight_io();

        let workers = std::mem::take(&mut self.workers);
        self.worker_ids.clear();
        for worker in workers {
            let _ = worker.join();
        }
        self.shared.active_workers.store(0, Ordering::SeqCst);
        self.shared.completion_pending.store(0, Ordering::SeqCst);

        // Reset every counter: GetProgress() must not expose a partial run after a failed Start.
        self.shared.total_files.store(0, Ordering::SeqCst);
        self.shared.completed_files.store(0, Ordering::SeqCst);
        self.shared.failed_files.store(0, Ordering::SeqCst);
        self.shared.skipped_files.store(0, Ordering::SeqCst);
        self.shared.skipped_bytes.store(0, Ordering::SeqCst);
        self.shared.total_bytes.store(0, Ordering::SeqCst);
        self.shared.completed_bytes.store(0, Ordering::SeqCst);
        self.shared
            .last_progress_report_ns
            .store(0, Ordering::Relaxed);
        self.shared
            .speed_samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.shared.pending_speed_bytes.store(0, Ordering::Relaxed);
        self.shared
            .last_speed_flush_ns
            .store(-SPEED_SAMPLE_COALESCE_NS, Ordering::Relaxed);
        self.shared
            .worker_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.shared
            .directory_moves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.shared.parent_dir_cache.clear();
        self.shared.completion_committed.store(false, Ordering::SeqCst);

        self.shared.is_running.store(false, Ordering::SeqCst);
        self.shared.is_paused.store(false, Ordering::SeqCst);
        self.shared.cancel_requested.store(false, Ordering::SeqCst);
        self.shared.state_machine.reset();

        // Give the still-queued items a terminal Cancelled status so UI rows cannot stay Queued.
        let dropped = self.shared.queue.drain();
        self.shared.queue.clear();
        for mut item in dropped {
            item.state = ItemState::Cancelled;
            self.shared.notify_item_status(&item);
        }
    }
}

impl Default for CopyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CopyEngine {
    fn drop(&mut self) {
        // Stop invoking user callbacks before tearing the run down: their captures may already be
        // destroyed at this point (P2-4).
        {
            let mut callbacks = self.shared.lock_callbacks();
            callbacks.progress = None;
            callbacks.item_status = None;
            callbacks.conflict = None;
        }
        self.shared.state_machine.set_state_change_callback(None);

        self.cancel();
        self.wait();
    }
}

/// Worker thread body: runs the whole run under one catch fence so an internal panic can never
/// leave `active_workers` above zero (which would deadlock `Wait`).
fn worker_thread_loop(shared: Arc<Shared>) {
    let mut gate_opened = false;

    // Duplicate our thread handle so Cancel() can abort a blocking ReadFile/WriteFile with
    // CancelSynchronousIo instead of hanging forever (P1-5).
    let mut thread_handle = HANDLE(std::ptr::null_mut());
    // SAFETY: the source/target process handles are pseudo-handles and `thread_handle` is a valid
    // out-parameter.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut thread_handle,
            THREAD_TERMINATE.0,
            BOOL(0),
            DUPLICATE_SAME_ACCESS,
        )
    }
    .is_ok();
    let registered_raw = if duplicated {
        let handle = thread_handle;
        shared
            .worker_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(ScopedHandle::new(handle));
        Some(handle)
    } else {
        None
    };

    let _ = catch_unwind(AssertUnwindSafe(|| {
        // Two-phase start gate: wait until Start() created the full pool and sealed the queue.
        if shared.start_gate_event.is_valid() {
            // SAFETY: the event handle is valid.
            let wait_result =
                unsafe { WaitForSingleObject(shared.start_gate_event.get(), INFINITE) };
            gate_opened =
                wait_result == WAIT_OBJECT_0 && shared.start_gate_open.load(Ordering::Acquire);
        }

        if gate_opened {
            let options = shared.options_snapshot();
            if options.prevent_sleep {
                unsafe {
                    let _ = SetThreadExecutionState(
                        EXECUTION_STATE(ES_CONTINUOUS.0 | ES_SYSTEM_REQUIRED.0),
                    );
                }
            }
            if options.low_io {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
                }
                OVERLAPPED_IO_COUNTERS
                    .low_io_threads
                    .fetch_add(1, Ordering::SeqCst);
            }
            match options.cpu_affinity {
                crate::core::types::CpuAffinity::OneCpu => {
                    if pin_worker_thread(0) {
                        OVERLAPPED_IO_COUNTERS
                            .affinity_threads
                            .fetch_add(1, Ordering::SeqCst);
                    }
                }
                crate::core::types::CpuAffinity::SeparateCpu => {
                    static WORKER_COUNTER: std::sync::atomic::AtomicUsize =
                        std::sync::atomic::AtomicUsize::new(0);
                    let idx = WORKER_COUNTER.fetch_add(1, Ordering::Relaxed);
                    if pin_worker_thread(idx) {
                        OVERLAPPED_IO_COUNTERS
                            .affinity_threads
                            .fetch_add(1, Ordering::SeqCst);
                    }
                }
                crate::core::types::CpuAffinity::None => {}
            }
            // Run off-thread pre-flight (`estimate_mode`, `sync_delete_first`) before workers pop
            // items so `CopyEngine::start()` never blocks the UI thread (`HZ-2`, `HZ-3`).
            shared.ensure_preflight_complete(&options);

            // One documented helper decides buffer vs I/O-unit precedence (see
            // `CopyOptions::io_chunk_bytes`); never allocate from the raw fields here.
            let mut buffer = vec![0u8; options.io_chunk_bytes()];
            let ftp_client = FtpClient::new().ok();
            let mut scratch = WorkerScratch::new(ftp_client.as_ref());

            let mut batch: Vec<JobItem> = Vec::with_capacity(32);
            while !shared.cancel_requested.load(Ordering::SeqCst) {
                if !shared.queue.pop_batch(32, &shared.cancel_requested, &mut batch) {
                    break;
                }
                let mut prefetched = batch.drain(..);
                while let Some(item) = prefetched.next() {
                    if shared.cancel_requested.load(Ordering::SeqCst)
                        || shared.stop_on_error.load(Ordering::Acquire)
                    {
                        // Completion reconciles these entries together with the rest of the queue.
                        shared.queue.push_owned(std::iter::once(item).chain(prefetched));
                        break;
                    }
                    let _drive_guard = if options.disk_aware_queue || options.enhanced_media {
                        let guard = shared.acquire_queue_gate_cached(
                            &item.source,
                            &item.destination,
                            &options,
                            &mut scratch,
                        );
                        guard
                    } else {
                        None
                    };
                    if shared.cancel_requested.load(Ordering::Acquire)
                        || shared.stop_on_error.load(Ordering::Acquire)
                    {
                        shared.queue.push_owned(std::iter::once(item).chain(prefetched));
                        break;
                    }
                    shared.process_item(item, &mut buffer, &options, &mut scratch);
                }
            }
        }
    }));

    // Announce the completion phase before the active counter reaches zero, so the cancel sweep
    // keeps aborting (P2-41); the sweep stops once every worker has left this phase.
    shared.completion_pending.fetch_add(1, Ordering::AcqRel);
    if gate_opened && shared.active_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
        shared.commit_completion();
    }
    shared.completion_pending.fetch_sub(1, Ordering::AcqRel);

    // Unregister the CancelSynchronousIo handle only after commit completion (P2-41).
    if let Some(raw) = registered_raw {
        let mut handles = shared
            .worker_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(position) = handles.iter().position(|handle| handle.get() == raw) {
            let handle = handles.remove(position);
            drop(handle); // closes the duplicated thread handle
        }
    }

    // Always clear any per-thread sleep prevention set on this worker before exit.
    unsafe {
        let _ = SetThreadExecutionState(ES_CONTINUOUS);
    }

    // Wake bounded WaitFor() callers.
    drop(
        shared
            .completion_mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    shared.completion_cv.notify_all();
}

/// CPUs the process may actually run on, as a mask (`0` when the query failed).
fn process_affinity_mask() -> usize {
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    // SAFETY: both out-parameters are valid and the process pseudo-handle needs no closing.
    let ok = unsafe {
        windows::Win32::System::Threading::GetProcessAffinityMask(
            GetCurrentProcess(),
            &mut process_mask,
            &mut system_mask,
        )
    }
    .is_ok();
    if ok && process_mask != 0 {
        process_mask
    } else {
        0
    }
}

/// Pins the calling thread to the `index`-th CPU the process may use.
///
/// Returns `false` when the OS refused the mask (a hand-edited setting or a restricted job
/// object): the caller must then **not** count the pin, because reporting a pin that did not
/// happen is exactly the kind of dishonest statistic this engine avoids. The previous
/// implementation also indexed CPUs up to 63 regardless of how many existed.
fn pin_worker_thread(index: usize) -> bool {
    let mask = process_affinity_mask();
    let candidates: Vec<usize> = (0..usize::BITS as usize)
        .filter(|bit| mask != 0 && (mask & (1usize << bit)) != 0)
        .collect();
    let cpu = if candidates.is_empty() {
        // Fall back to the OS-visible CPU count when the mask query is unavailable.
        let count = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1);
        index % count.max(1)
    } else {
        candidates[index % candidates.len()]
    };
    if cpu >= usize::BITS as usize {
        return false;
    }
    // SAFETY: pinning the calling thread needs no other precondition; a zero return means the
    // OS rejected the mask and nothing changed.
    unsafe {
        windows::Win32::System::Threading::SetThreadAffinityMask(
            GetCurrentThread(),
            1usize << cpu,
        ) != 0
    }
}

fn create_manual_reset_event(initial_state: bool) -> ScopedHandle {
    // SAFETY: no preconditions; the event has no name and no security attributes.
    unsafe {
        CreateEventW(
            None,
            BOOL(1),
            BOOL(if initial_state { 1 } else { 0 }),
            PCWSTR::null(),
        )
    }
    .ok()
    .map(ScopedHandle::new)
    .unwrap_or_default()
}

fn last_error_code_local() -> u32 {
    // SAFETY: GetLastError has no preconditions.
    unsafe { GetLastError().0 }
}

/// A sibling is armed only after exclusive creation. Failed fast paths therefore
/// cannot unlink the destination or a staging file owned by another process.
struct DestinationTransaction<'a> {
    shared: &'a Shared,
    path: String,
    owned: bool,
}

impl<'a> DestinationTransaction<'a> {
    fn new(shared: &'a Shared, destination: &str) -> Self {
        Self { shared, path: make_staging_path(destination), owned: false }
    }

    fn commit(mut self, destination: &str, options: &CopyOptions) -> Result<(), u32> {
        self.owned = true;
        self.shared.commit_staged_download(&self.path, destination, options.force_overwrite_readonly)?;
        self.owned = false;
        Ok(())
    }
}

impl Drop for DestinationTransaction<'_> {
    fn drop(&mut self) {
        if self.owned && !self.shared.remove_staging_file(&self.path) {
            record_failure_detail(&self.path, "Could not remove staging file");
        }
    }
}

fn make_staging_path(destination_extended: &str) -> String {
    format!(
        "{destination_extended}.supercopy_tmp_{}_{}",
        // SAFETY: GetCurrentProcessId has no preconditions.
        unsafe { GetCurrentProcessId() },
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn secure_delete_file(path_extended: &str, wipe: bool, nsa_wipe: bool) -> Result<(), u32> {
    secure_delete_file_cancellable(path_extended, wipe, nsa_wipe, None)
}

fn secure_delete_file_cancellable(
    path_extended: &str,
    wipe: bool,
    nsa_wipe: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(), u32> {
    if path_extended.is_empty() {
        return Ok(());
    }
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(ERROR_OPERATION_ABORTED.0);
    }
    // Never open or wipe through a reparse point: a Move/Delete of a symlink or junction must
    // remove only the link itself, never the link target (SymlinkPolicy Skip/CopyAsLink contract).
    if is_reparse_point(path_extended) {
        return delete_link_only(path_extended);
    }
    // Hardlink data-safety guard (`DS-8`): if other hardlinks share this inode (`links > 1`),
    // overwriting the data in-place would corrupt every sibling hardlink elsewhere on the volume!
    // Unlink only instead of wiping shared data blocks.
    let has_hardlink_siblings = crate::core::fs_extra::file_identity(path_extended)
        .is_some_and(|(_, _, links)| links > 1);
    let wide = to_wide(path_extended);
    if wipe && !has_hardlink_siblings && file_exists(path_extended) {
        let size = get_file_size(path_extended);
        if size > 0 {
            clear_read_only(path_extended);
            let handle = unsafe {
                CreateFileW(
                    wide_ptr(&wide),
                    GENERIC_WRITE.0,
                    FILE_SHARE_READ,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_SEQUENTIAL_SCAN | windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH,
                    HANDLE(std::ptr::null_mut()),
                )
            }
            .map_err(|_| {
                let err = last_error_code_local();
                if err != 0 { err } else { ERROR_WRITE_FAULT.0 }
            })?;
            let scoped = ScopedHandle::new(handle);
            let passes = if nsa_wipe { 3 } else { 1 };
            let mut rng = if nsa_wipe { Some(crate::core::fs_extra::WipeRng::new()) } else { None };
            let mut buffer = vec![0u8; 1024 * 1024];
            for pass in 0..passes {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Err(ERROR_OPERATION_ABORTED.0);
                }
                if unsafe { SetFilePointerEx(scoped.get(), 0, None, FILE_BEGIN) }.is_err() {
                    let err = last_error_code_local();
                    return Err(if err != 0 { err } else { ERROR_WRITE_FAULT.0 });
                }
                let is_random = nsa_wipe && (pass == 0 || pass == 1);
                let mut remaining = size;
                while remaining > 0 {
                    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                        return Err(ERROR_OPERATION_ABORTED.0);
                    }
                    let to_write = remaining.min(buffer.len() as u64) as u32;
                    if is_random {
                        if let Some(r) = rng.as_mut() {
                            r.fill(&mut buffer[..to_write as usize]);
                        }
                    } else {
                        buffer[..to_write as usize].fill(0);
                    }
                    let mut written = 0u32;
                    let write_ok = unsafe {
                        WriteFile(
                            scoped.get(),
                            Some(&buffer[..to_write as usize]),
                            Some(&mut written),
                            None,
                        )
                    };
                    if write_ok.is_err() || written == 0 {
                        let err = last_error_code_local();
                        if cancel.is_some_and(|c| c.load(Ordering::SeqCst))
                            || err == ERROR_OPERATION_ABORTED.0
                        {
                            return Err(ERROR_OPERATION_ABORTED.0);
                        }
                        return Err(if err != 0 { err } else { ERROR_WRITE_FAULT.0 });
                    }
                    remaining -= written as u64;
                }
                let _ = unsafe { FlushFileBuffers(scoped.get()) };
            }
        }
    }

    remove_file_with_readonly_retry_cancellable(path_extended, cancel)
}

fn remove_file_with_readonly_retry(path_extended: &str) -> Result<(), u32> {
    remove_file_with_readonly_retry_cancellable(path_extended, None)
}

fn remove_file_with_readonly_retry_cancellable(
    path_extended: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), u32> {
    if path_extended.is_empty() {
        return Ok(());
    }
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(ERROR_OPERATION_ABORTED.0);
    }
    let wide = to_wide(path_extended);
    // SAFETY: the path is NUL-terminated.
    if unsafe { DeleteFileW(wide_ptr(&wide)) }.is_ok() {
        return Ok(());
    }
    let mut delete_error = last_error_code_local();
    if delete_error == ERROR_FILE_NOT_FOUND.0 || delete_error == ERROR_PATH_NOT_FOUND.0 {
        return Ok(());
    }
    if delete_error == ERROR_OPERATION_ABORTED.0 {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(ERROR_OPERATION_ABORTED.0);
        }
        if unsafe { DeleteFileW(wide_ptr(&wide)) }.is_ok() {
            return Ok(());
        }
        delete_error = last_error_code_local();
    }

    // Clear read-only / hidden / system attributes and retry with short cancellable backoff for
    // transient AV / Explorer thumbnail locks (ERROR_SHARING_VIOLATION=32, LOCK_VIOLATION=33, ACCESS_DENIED=5).
    const RETRY_DELAYS_MS: [u64; 5] = [20, 50, 100, 200, 400];
    for (attempt, &delay_ms) in RETRY_DELAYS_MS.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(ERROR_OPERATION_ABORTED.0);
        }
        let attributes = unsafe { GetFileAttributesW(wide_ptr(&wide)) };
        let clear_mask = FILE_ATTRIBUTE_READONLY.0 | 0x2u32 /* HIDDEN */ | 0x4u32 /* SYSTEM */;
        if attributes != INVALID_FILE_ATTRIBUTES && (attributes & clear_mask) != 0 {
            let cleared = attributes & !clear_mask;
            let _ = unsafe {
                SetFileAttributesW(wide_ptr(&wide), FILE_FLAGS_AND_ATTRIBUTES(cleared))
            };
        }
        if attempt > 0 {
            let mut rem = delay_ms;
            while rem > 0 {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Err(ERROR_OPERATION_ABORTED.0);
                }
                let slice = rem.min(10);
                std::thread::sleep(std::time::Duration::from_millis(slice));
                rem -= slice;
            }
        }
        if unsafe { DeleteFileW(wide_ptr(&wide)) }.is_ok() {
            return Ok(());
        }
        delete_error = last_error_code_local();
        if delete_error == ERROR_FILE_NOT_FOUND.0 || delete_error == ERROR_PATH_NOT_FOUND.0 {
            return Ok(());
        }
        if delete_error != 32 && delete_error != 33 && delete_error != ERROR_ACCESS_DENIED.0 {
            break;
        }
    }
    crate::platform::console::log_event(
        "MOVE-ERROR",
        &format!(
            "刪除移動來源檔失敗 (err {}): {}",
            delete_error, path_extended
        ),
    );
    Err(if delete_error != 0 {
        delete_error
    } else {
        ERROR_ACCESS_DENIED.0
    })
}

fn is_directory_empty(path: &str) -> bool {
    let pattern = combine_path(&to_extended_path(path), "*");
    let wide = to_wide(&pattern);
    let mut find_data = WIN32_FIND_DATAW::default();
    // SAFETY: the pattern is NUL-terminated and `find_data` is a valid out-parameter.
    let Ok(handle) = (unsafe { FindFirstFileW(wide_ptr(&wide), &mut find_data) }) else {
        return false;
    };
    let handle = ScopedFindHandle::new(handle);
    loop {
        let name = from_wide(&find_data.cFileName);
        if name != "." && name != ".." {
            return false;
        }
        // SAFETY: the search handle is live and `find_data` is valid.
        if unsafe { FindNextFileW(handle.get(), &mut find_data) }.is_err() {
            break;
        }
    }
    true
}

fn canonical_path_key(path: &str) -> String {
    // Deliberately no NormalizePath()/GetFullPathNameW() here: this runs once per item (P2-27).
    let mut key = strip_extended_prefix(path).replace('/', "\\");
    while key.ends_with('\\') {
        key.pop();
    }
    key.to_lowercase()
}

unsafe extern "system" fn copy_progress_stub(
    _total_file_size: i64,
    _total_bytes_transferred: i64,
    _stream_size: i64,
    _stream_bytes_transferred: i64,
    _stream_number: u32,
    _callback_reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _source_file: HANDLE,
    _destination_file: HANDLE,
    data: *const core::ffi::c_void,
) -> u32 {
    if data.is_null() {
        return PROGRESS_CONTINUE;
    }
    // SAFETY: the engine passes a pointer to its live `cancel_requested` flag.
    let cancel_requested = unsafe { &*(data as *const AtomicBool) };
    if cancel_requested.load(Ordering::SeqCst) {
        PROGRESS_CANCEL
    } else {
        PROGRESS_CONTINUE
    }
}

/// Computes the hash of the file at `path` using the requested algorithm.
pub(crate) fn hash_file(path: &str, algo: crate::core::hash::HashAlgo) -> Result<Vec<u8>, u32> {
    hash_file_opt_cancel(path, algo, None)
}

fn hash_file_cancellable(
    path: &str,
    algo: crate::core::hash::HashAlgo,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, u32> {
    hash_file_opt_cancel(path, algo, Some(cancel))
}

fn hash_file_opt_cancel(
    path: &str,
    algo: crate::core::hash::HashAlgo,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, u32> {
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(ERROR_OPERATION_ABORTED.0);
    }
    let extended = to_extended_path(path);
    let wide = to_wide(&extended);
    // SAFETY: the path is NUL-terminated. Open with full share flags so actively read/seeded files
    // can be hashed cleanly without spurious sharing violations (`DS-1`).
    let handle = unsafe {
        CreateFileW(
            wide_ptr(&wide),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            HANDLE(std::ptr::null_mut()),
        )
    }
    .map_err(|_| {
        let error = last_error_code_local();
        if error != 0 {
            error
        } else {
            ERROR_READ_FAULT.0
        }
    })?;
    let handle = ScopedHandle::new(handle);

    let mut hasher = crate::core::hash::FileHasher::new(algo);
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(ERROR_OPERATION_ABORTED.0);
        }
        let mut bytes_read = 0u32;
        // SAFETY: the handle is valid and the buffer is valid for the call.
        if unsafe {
            ReadFile(
                handle.get(),
                Some(buffer.as_mut_slice()),
                Some(&mut bytes_read),
                None,
            )
        }
        .is_err()
        {
            let error = last_error_code_local();
            return Err(if error != 0 {
                error
            } else {
                ERROR_READ_FAULT.0
            });
        }
        if bytes_read == 0 {
            break;
        }
        hasher
            .update(&buffer[..bytes_read as usize])
            .map_err(|_| ERROR_READ_FAULT.0)?;
    }
    hasher.finish().map_err(|_| ERROR_READ_FAULT.0)
}

/// Computes the SHA-256 of the file at `path`. Public to the crate's tests; the engine uses it for
/// optional post-copy verification (DESIGN.md §7.7).
#[allow(dead_code)]
pub(crate) fn sha256_file(path: &str) -> Result<[u8; 32], u32> {
    let bytes = hash_file(path, crate::core::hash::HashAlgo::Sha256)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes[..32]);
    Ok(out)
}

fn verify_file_checksum_cancellable(
    source_path: &str,
    destination_path: &str,
    algo: crate::core::hash::HashAlgo,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, u32> {
    let source_hash = hash_file_cancellable(source_path, algo, cancel)?;
    let destination_hash = hash_file_cancellable(destination_path, algo, cancel)?;
    if crate::core::simd::compare_blocks_simd(&source_hash, &destination_hash).is_some() {
        return Err(ERROR_CRC.0);
    }
    Ok(source_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::crypto_hash::Sha256;
    use crate::core::handle::test_support::TestDir;

    fn write_pattern(path: &str, size: usize) {
        let mut data = vec![0u8; size];
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        std::fs::write(path, data).expect("write test file");
    }

    fn make_item(id: u64, source: &str, destination: &str, size: u64, kind: JobKind) -> JobItem {
        JobItem {
            id,
            source: source.to_owned(),
            destination: destination.to_owned(),
            size,
            kind,
            ..JobItem::default()
        }
    }

    #[test]
    fn transport_success_after_cancel_is_cancelled_not_done() {
        let engine = CopyEngine::new();
        let shared: &Shared = &engine.shared;
        let mut item = make_item(
            1,
            "sftp://nas/export/a.bin",
            "C:\\local\\a.bin",
            3,
            JobKind::Move,
        );
        item.state = ItemState::Copying;
        assert!(!shared.transport_result_after_cancel(&mut item, 3));
        assert_eq!(item.state, ItemState::Copying);
        engine.cancel();
        assert!(shared.transport_result_after_cancel(&mut item, 3));
        assert_eq!(item.state, ItemState::Cancelled);
        assert_eq!(item.bytes_transferred, 3);
        // A cancelled transfer must not be counted as a completed or failed file.
        assert_eq!(shared.completed_files.load(Ordering::SeqCst), 0);
        assert_eq!(shared.failed_files.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn move_source_delete_failure_is_a_warning_not_a_swallow() {
        let engine = CopyEngine::new();
        let shared: &Shared = &engine.shared;
        let mut item = make_item(
            2,
            "nfs://nas/export/a.bin",
            "C:\\local\\a.bin",
            3,
            JobKind::Move,
        );
        item.state = ItemState::Done;
        shared.warn_item(
            &mut item,
            "the Move source could not be deleted: permission denied".to_string(),
        );
        assert_eq!(item.state, ItemState::Done, "the transfer itself succeeded");
        assert!(item.error_message.contains("Warning"), "{}", item.error_message);
        assert!(item.error_message.contains("permission denied"));
        shared.warn_item(&mut item, "second warning".to_string());
        assert!(item.error_message.contains("second warning"));
        assert_eq!(shared.failed_files.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn sha256_matches_known_vectors() {
        let empty = Sha256::new().finalize();
        assert_eq!(
            empty,
            [
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55
            ]
        );

        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        let digest = hasher.finalize();
        assert_eq!(
            digest,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }

    #[test]
    fn small_file_copy_uses_fast_path_and_preserves_content() {
        let temp = TestDir::new("engine_small");
        let source = temp.join("small_source.bin");
        let destination = temp.join("small_destination.bin");
        write_pattern(&source, 4096);

        let options = CopyOptions {
            workers: 1,
            small_file_bytes: 8192,
            verify: false,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(1, &source, &destination, 4096, JobKind::Copy)],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert!(file_exists(&destination));
        assert_eq!(get_file_size(&destination), 4096);
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&destination).expect("destination hash")
        );
    }

    #[test]
    fn large_file_copy_streams_and_verifies_sha256() {
        let temp = TestDir::new("engine_large");
        let source = temp.join("large_source.bin");
        let destination = temp.join("large_destination.bin");
        let size = 6 * 1024 * 1024;
        write_pattern(&source, size);

        let options = CopyOptions {
            workers: 2,
            buffer_bytes: 64 * 1024,
            small_file_bytes: 0, // force the streaming path
            verify: true,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(
                2,
                &source,
                &destination,
                size as u64,
                JobKind::Copy
            )],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(get_file_size(&destination), size as u64);
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&destination).expect("destination hash")
        );
        assert_eq!(engine.progress().completed_files, 1);
    }

    #[test]
    fn same_volume_move_is_a_rename() {
        let temp = TestDir::new("engine_move");
        let source = temp.join("move_source.bin");
        let destination = temp.join("move_destination.bin");
        write_pattern(&source, 256 * 1024);

        let options = CopyOptions {
            workers: 1,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(
                3,
                &source,
                &destination,
                256 * 1024,
                JobKind::Move
            )],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert!(!file_exists(&source));
        assert!(file_exists(&destination));
        assert_eq!(get_file_size(&destination), 256 * 1024);
    }

    #[test]
    fn start_rejects_empty_job_lists_and_reuses_the_engine() {
        let temp = TestDir::new("engine_reuse");
        let source = temp.join("reuse_source.bin");
        let destination = temp.join("reuse_destination.bin");
        write_pattern(&source, 64 * 1024);

        let options = CopyOptions {
            workers: 1,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(!engine.start(&[], &options));

        assert!(engine.start(
            &[make_item(
                4,
                &source,
                &destination,
                64 * 1024,
                JobKind::Copy
            )],
            &options
        ));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&destination).expect("destination hash")
        );
    }

    #[test]
    fn missing_source_fails_without_creating_a_destination() {
        let temp = TestDir::new("engine_missing");
        let source = temp.join("missing_source.bin");
        let destination = temp.join("missing_destination.bin");
        let options = CopyOptions {
            workers: 1,
            retry_count: 0,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(5, &source, &destination, 0, JobKind::Copy)],
            &options
        ));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Failed);
        assert!(!file_exists(&destination));
    }

    #[test]
    fn skip_policy_preserves_existing_destination() {
        use crate::core::types::ConflictPolicy;

        let temp = TestDir::new("engine_skip");
        let source = temp.join("skip_source.bin");
        let destination = temp.join("skip_destination.bin");
        write_pattern(&source, 1024);
        write_pattern(&destination, 2048);
        let destination_hash = sha256_file(&destination).expect("destination hash");

        let options = CopyOptions {
            workers: 1,
            conflict: ConflictPolicy::Skip,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(6, &source, &destination, 1024, JobKind::Copy)],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(get_file_size(&destination), 2048);
        assert_eq!(
            sha256_file(&destination).expect("destination hash"),
            destination_hash
        );
        assert_eq!(engine.progress().skipped_files, 1);
    }

    #[test]
    fn rename_policy_writes_to_unique_name() {
        use crate::core::types::ConflictPolicy;

        let temp = TestDir::new("engine_rename");
        let source = temp.join("rename_source.bin");
        let destination = temp.join("sample.bin");
        write_pattern(&source, 1024);
        std::fs::write(&destination, b"keep me").expect("write existing destination");

        let options = CopyOptions {
            workers: 1,
            conflict: ConflictPolicy::Rename,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(7, &source, &destination, 1024, JobKind::Copy)],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(
            std::fs::read(&destination).expect("original destination"),
            b"keep me"
        );
        let renamed = temp.join("sample (1).bin");
        assert!(file_exists(&renamed));
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&renamed).expect("renamed hash")
        );
    }

    #[test]
    fn read_only_destination_is_overwritten() {
        use crate::core::metadata::{get_attributes, set_attributes};
        use crate::core::types::ConflictPolicy;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;

        let temp = TestDir::new("engine_readonly");
        let source = temp.join("readonly_source.bin");
        let destination = temp.join("readonly_destination.bin");
        write_pattern(&source, 1024);
        write_pattern(&destination, 2048);
        assert!(set_attributes(&destination, FILE_ATTRIBUTE_READONLY.0));

        let options = CopyOptions {
            workers: 1,
            conflict: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(8, &source, &destination, 1024, JobKind::Copy)],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(get_file_size(&destination), 1024);
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&destination).expect("destination hash")
        );
        assert_eq!(
            get_attributes(&destination) & FILE_ATTRIBUTE_READONLY.0,
            0,
            "source attributes (normal) must replace the read-only destination attributes"
        );
    }

    #[test]
    fn directory_tree_move_removes_the_source_after_its_children() {
        let temp = TestDir::new("engine_dir_move");
        let source_directory = temp.join("tree_source");
        let destination_directory = temp.join("tree_destination");
        assert!(ensure_directory_exists(&source_directory));
        let source_file = combine_path(&source_directory, "payload.bin");
        let destination_file = combine_path(&destination_directory, "payload.bin");
        write_pattern(&source_file, 256 * 1024);

        let items = [
            make_item(
                9,
                &source_directory,
                &destination_directory,
                0,
                JobKind::Move,
            ),
            make_item(
                10,
                &source_file,
                &destination_file,
                256 * 1024,
                JobKind::Move,
            ),
        ];
        let mut directory_item = items[0].clone();
        directory_item.is_directory = true;
        let items = [directory_item, items[1].clone()];

        let options = CopyOptions {
            workers: 1,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert!(!directory_exists(&source_directory));
        assert!(directory_exists(&destination_directory));
        assert!(file_exists(&destination_file));
        assert_eq!(get_file_size(&destination_file), 256 * 1024);
    }

    fn wait_until(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if predicate() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn pause_and_resume_round_trip() {
        let temp = TestDir::new("engine_pause");
        let source = temp.join("pause_source.bin");
        let destination = temp.join("pause_destination.bin");
        let size = 8 * 1024 * 1024;
        write_pattern(&source, size);

        let options = CopyOptions {
            workers: 1,
            buffer_bytes: 64 * 1024,
            small_file_bytes: 0,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        engine.arm_test_pause_on_progress();
        assert!(engine.start(
            &[make_item(
                11,
                &source,
                &destination,
                size as u64,
                JobKind::Copy
            )],
            &options
        ));

        assert!(
            wait_until(|| engine.is_paused(), Duration::from_secs(5)),
            "worker must pause after the first chunk"
        );
        assert_eq!(engine.state(), EngineState::Paused);

        engine.resume();
        assert!(!engine.is_paused());
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(get_file_size(&destination), size as u64);
        assert_eq!(
            sha256_file(&source).expect("source hash"),
            sha256_file(&destination).expect("destination hash")
        );
    }

    #[test]
    fn cancel_removes_the_partial_destination() {
        let temp = TestDir::new("engine_cancel");
        let source = temp.join("cancel_source.bin");
        let destination = temp.join("cancel_destination.bin");
        let size = 8 * 1024 * 1024;
        write_pattern(&source, size);

        let options = CopyOptions {
            workers: 1,
            buffer_bytes: 64 * 1024,
            small_file_bytes: 0,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        engine.arm_test_cancel_on_progress();
        assert!(engine.start(
            &[make_item(
                12,
                &source,
                &destination,
                size as u64,
                JobKind::Copy
            )],
            &options
        ));
        engine.wait();

        assert!(engine.is_cancelled());
        assert_eq!(engine.state(), EngineState::Cancelled);
        assert!(!file_exists(&destination));
        let progress = engine.progress();
        assert_eq!(progress.failed_files, 0);
        assert_eq!(progress.completed_files, 0);
        assert_eq!(progress.completed_bytes, 0);
    }

    // -----------------------------------------------------------------------------------------
    // Staged remote downloads (t9 MEDIUM): a remote→local leg must never overwrite the real
    // destination until it has completed (and verified), and a failure must keep the old file.
    // -----------------------------------------------------------------------------------------

    fn staged_download_options() -> CopyOptions {
        CopyOptions {
            workers: 1,
            buffer_bytes: 64 * 1024,
            small_file_bytes: 0,
            ..CopyOptions::default()
        }
    }

    #[test]
    fn staged_remote_download_commits_the_staging_file_on_success() {
        let temp = TestDir::new("engine_staged_commit");
        let destination = temp.join("download.bin");
        std::fs::write(&destination, b"old contents").expect("seed destination");
        let engine = CopyEngine::new();
        let mut item = make_item(
            1,
            "ftp://alice:secret@host.invalid/remote.bin",
            &destination,
            0,
            JobKind::Copy,
        );
        let options = staged_download_options();

        let bytes = engine
            .shared
            .run_staged_remote_download(&mut item, &options, |staging| {
                assert!(
                    staging.contains("supercopy_tmp_"),
                    "the leg must receive a staging sibling, not the destination: {staging}"
                );
                assert!(!file_exists(&destination) || std::fs::read(&destination).unwrap() == b"old contents");
                std::fs::write(staging, b"new contents").expect("write staging");
                Ok(12)
            })
            .expect("staged download succeeds");

        assert_eq!(bytes, 12);
        assert_eq!(
            std::fs::read(&destination).expect("destination readable"),
            b"new contents",
            "the staging file must be renamed over the destination"
        );
        let leftovers: Vec<String> = std::fs::read_dir(temp.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("supercopy_tmp_"))
            .collect();
        assert!(leftovers.is_empty(), "staging must be gone: {leftovers:?}");
    }

    #[test]
    fn staged_remote_download_failure_keeps_the_existing_destination() {
        let temp = TestDir::new("engine_staged_failure");
        let destination = temp.join("download.bin");
        std::fs::write(&destination, b"old contents").expect("seed destination");
        let engine = CopyEngine::new();
        let mut item = make_item(
            2,
            "ftp://alice:secret@host.invalid/remote.bin",
            &destination,
            0,
            JobKind::Copy,
        );
        let options = staged_download_options();

        let error = engine
            .shared
            .run_staged_remote_download(&mut item, &options, |staging| {
                std::fs::write(staging, b"partial").expect("write staging");
                Err("the server dropped the connection".to_owned())
            })
            .expect_err("the leg fails");
        assert!(error.contains("dropped the connection"), "{error}");
        assert_eq!(
            std::fs::read(&destination).expect("destination readable"),
            b"old contents",
            "a failed download must never overwrite or delete the existing destination"
        );
    }

    #[test]
    fn staged_remote_download_cancel_keeps_the_existing_destination_and_removes_the_staging_file() {
        let temp = TestDir::new("engine_staged_cancel");
        let destination = temp.join("download.bin");
        std::fs::write(&destination, b"old contents").expect("seed destination");
        let engine = CopyEngine::new();
        let mut item = make_item(
            3,
            "ftp://alice:secret@host.invalid/remote.bin",
            &destination,
            0,
            JobKind::Copy,
        );
        let options = staged_download_options();

        engine.shared.cancel();
        let error = engine
            .shared
            .run_staged_remote_download(&mut item, &options, |staging| {
                std::fs::write(staging, b"partial").expect("write staging");
                Ok(7)
            })
            .expect_err("a cancelled run fails the leg");
        assert!(error.to_lowercase().contains("cancelled"), "{error}");
        assert_eq!(
            std::fs::read(&destination).expect("destination readable"),
            b"old contents"
        );
        let leftovers: Vec<String> = std::fs::read_dir(temp.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("supercopy_tmp_"))
            .collect();
        assert!(leftovers.is_empty(), "cancel must remove the staging file: {leftovers:?}");
    }

    #[test]
    fn staged_remote_download_replaces_a_read_only_destination() {
        let temp = TestDir::new("engine_staged_readonly");
        let destination = temp.join("download.bin");
        std::fs::write(&destination, b"old contents").expect("seed destination");
        let mut attributes = get_attributes(&destination);
        attributes |= FILE_ATTRIBUTE_READONLY.0;
        assert!(set_attributes(&destination, attributes));
        let engine = CopyEngine::new();
        let mut item = make_item(
            4,
            "ftp://alice:secret@host.invalid/remote.bin",
            &destination,
            0,
            JobKind::Copy,
        );
        let options = staged_download_options();

        engine
            .shared
            .run_staged_remote_download(&mut item, &options, |staging| {
                std::fs::write(staging, b"new contents").expect("write staging");
                Ok(12)
            })
            .expect("a read-only destination is overwritten when the policy allows it");
        assert_eq!(
            std::fs::read(&destination).expect("destination readable"),
            b"new contents"
        );
    }

    // -----------------------------------------------------------------------------------------
    // Transfer-log masking (t9 HIGH): a log line must never carry a remote password.
    // -----------------------------------------------------------------------------------------

    #[test]
    fn the_transfer_log_masks_remote_credentials() {
        let temp = TestDir::new("engine_log_mask");
        let path = temp.join("transfer.log");
        let mut config = crate::core::transfer_log::TransferLogConfig {
            enabled: true,
            path: path.clone(),
            verbosity: 2,
            history_count: 0,
            error_log: true,
            log_src_hash: false,
            log_acl_errors: true,
            log_ads_errors: true,
            hash_algo: crate::core::hash::HashAlgo::Sha256,
        };
        config.hash_algo = crate::core::hash::HashAlgo::Sha256;
        let mut log = crate::core::transfer_log::TransferLog::open(config).expect("log open");
        log.record_success(
            "ftp://alice:s3cret@host.invalid/a.bin",
            "webdavs://bob:hunter2@dest.invalid/b.bin",
            10,
        );
        log.record_failure("sftp://carol:pw123@host.invalid/c.bin", "connection refused");
        log.record_acl_error("nfs://host/export/file", "ACL denied");
        let contents = std::fs::read_to_string(&path).expect("log readable");
        assert!(contents.contains("alice:***"), "{contents}");
        assert!(contents.contains("bob:***"), "{contents}");
        assert!(contents.contains("carol:***"), "{contents}");
        for secret in ["s3cret", "hunter2", "pw123"] {
            assert!(
                !contents.contains(secret),
                "the transfer log leaked '{secret}': {contents}"
            );
        }
    }
    /// Regression: verification I/O must never be added to `completed_bytes`. With
    /// `rateIncludesVerify` on, a verified copy used to report twice the total
    /// (`20.3 GB / 10.1 GB`) in the card, JSON progress and the run log.
    #[test]
    fn verify_io_never_inflates_completed_bytes_past_the_total() {
        let temp = TestDir::new("engine_verify_bytes");
        let source = temp.join("verify_source.bin");
        let destination = temp.join("verify_destination.bin");
        let size = 6 * 1024 * 1024usize;
        write_pattern(&source, size);

        let options = CopyOptions {
            workers: 1,
            verify: true,
            verify_perfect: false,
            rate_includes_verify: true,
            ..CopyOptions::default()
        };
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(
                11,
                &source,
                &destination,
                size as u64,
                JobKind::Copy
            )],
            &options
        ));
        engine.wait();

        assert_eq!(engine.state(), EngineState::Completed);
        assert!(file_exists(&destination));
        let progress = engine.progress();
        assert_eq!(progress.total_bytes, size as u64);
        assert_eq!(
            progress.completed_bytes, size as u64,
            "verification I/O must not inflate the completed byte counter"
        );
        assert!(progress.completed_bytes <= progress.total_bytes);
    }

    #[test]
    fn mixed_batch_scheduler_uses_lpt_on_ssd_and_preserves_order_on_hdd() {
        let make = |id: u64, size: u64, is_dir: bool| JobItem {
            id,
            source: format!(r"C:\src\item_{id}"),
            destination: format!(r"D:\dst\item_{id}"),
            size,
            kind: JobKind::Copy,
            is_directory: is_dir,
            state: ItemState::Pending,
            bytes_transferred: 0,
            error_message: String::new(),
            error_code: 0,
            verified: false,
        };
        let input = vec![
            make(1, 1024, false),              // small
            make(2, 0, true),                  // dir
            make(3, 50 * 1024 * 1024, false),  // medium-large
            make(4, 2048, false),              // small
            make(5, 500 * 1024 * 1024, false), // huge
        ];

        let mut ssd = input.clone();
        schedule_mixed_batch_for_media(&mut ssd, BatchMediaKind::Ssd, 1024 * 1024);
        let ssd_ids: Vec<u64> = ssd.iter().map(|i| i.id).collect();
        assert_eq!(ssd_ids, vec![2, 5, 3, 1, 4]);

        let mut hdd = input;
        schedule_mixed_batch_for_media(&mut hdd, BatchMediaKind::Hdd, 1024 * 1024);
        let hdd_ids: Vec<u64> = hdd.iter().map(|i| i.id).collect();
        assert_eq!(hdd_ids, vec![2, 1, 3, 4, 5]);
    }

    #[test]
    fn partition_huge_file_ranges_is_aligned_and_exact() {
        let size = 300 * 1024 * 1024 + 12345;
        let ranges = partition_huge_file_ranges(size, 4, HUGE_FILE_RANGE_ALIGN_BYTES);
        assert_eq!(ranges.len(), 4);
        let mut expected_off = 0u64;
        for (idx, &(off, len)) in ranges.iter().enumerate() {
            assert_eq!(off, expected_off);
            assert!(len > 0);
            if idx + 1 < ranges.len() {
                assert_eq!(len % HUGE_FILE_RANGE_ALIGN_BYTES, 0);
            }
            expected_off += len;
        }
        assert_eq!(expected_off, size);
    }

    #[test]
    fn wsl2_9p_queue_limit_is_capped_at_two() {
        let ssd = VolumeFacts {
            disk_number: Some(0),
            is_rotational: Some(false),
            ..VolumeFacts::default()
        };
        let wsl = VolumeFacts {
            is_network: true,
            is_wsl: true,
            ..VolumeFacts::default()
        };
        let opts = CopyOptions {
            workers: 16,
            hdd_mode: crate::platform::topology::HddMode::DiffHdd,
            ..CopyOptions::default()
        };
        assert_eq!(
            resolve_queue_limit(&wsl, &ssd, r"\\wsl$\Ubuntu\home\a", r"C:\out\a", &opts),
            WSL_9P_PER_QUEUE_LIMIT
        );
        assert_eq!(
            resolve_queue_limit(
                &ssd,
                &wsl,
                r"C:\in\a",
                r"\\wsl.localhost\Ubuntu\home\a",
                &opts
            ),
            WSL_9P_PER_QUEUE_LIMIT
        );
    }

    #[test]
    fn dual_track_ema_eta_reflects_file_rate_on_small_files() {
        let engine = CopyEngine::new();
        // 1,000 tiny 1-byte files: 100 completed over 100ms -> ~1,000 files/s -> ~0.9s ETA.
        engine.shared.total_files.store(1000, Ordering::SeqCst);
        engine.shared.total_bytes.store(1000, Ordering::SeqCst);
        engine.shared.completed_files.store(100, Ordering::SeqCst);
        engine.shared.completed_bytes.store(100, Ordering::SeqCst);
        engine.shared.pending_speed_bytes.store(100, Ordering::SeqCst);

        let (_bps, eta) = engine.shared.calculate_speed_and_eta();
        assert!(eta > 0.0, "expected positive dual-track ETA, got {eta}");
    }

    #[test]
    fn rename_aside_replace_swaps_staging_file_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "supercopy_rename_aside_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let dest = dir.join("app.dll");
        let staging = dir.join("app.dll.scpart");
        std::fs::write(&dest, b"old-version").unwrap();
        std::fs::write(&staging, b"new-version").unwrap();

        let dest_ext = to_extended_path(&dest.to_string_lossy());
        let staging_ext = to_extended_path(&staging.to_string_lossy());
        try_rename_aside_replace(&staging_ext, &dest_ext).expect("rename-aside should succeed");

        assert_eq!(std::fs::read(&dest).unwrap(), b"new-version");
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}


/// Consulted after conflict resolution, before an existing destination can be modified.
pub type HistoryConsent = Arc<dyn Fn(&AtomicBool) -> bool + Send + Sync>;


/// Single producer tied to the engine borrow so late scanner callbacks cannot enter another run.
pub struct JobProducer<'a> {
    shared: &'a Shared,
    memory_limit: usize,
    largest: usize,
    finished: bool,
    next_id: u64,
}

impl JobProducer<'_> {
    pub fn progress(&self) -> CopyProgress { self.shared.progress() }
    pub fn cancel(&self) { self.shared.cancel(); }

    pub fn submit(&mut self, mut window: Vec<JobItem>) -> bool {
        if self.finished || window.len() > 128 || window.iter().any(|j| j.kind != JobKind::Copy) {
            return false;
        }
        let options = self.shared.options_snapshot();
        let allow_exact_dup = matches!(
            options.transfer_mode,
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite
        ) || matches!(
            options.conflict,
            crate::core::types::ConflictPolicy::Skip
                | crate::core::types::ConflictPolicy::Rename
                | crate::core::types::ConflictPolicy::Ask
        );
        if validate_destination_projection(&window, allow_exact_dup).is_err() { return false; }
        let Some(first) = window.first() else { return true };
        let source = self.shared.volume_probe_cache.facts_for(&first.source);
        let media = if options.enhanced_media && source.is_cdrom { BatchMediaKind::Optical } else { classify_batch_media(&source,
            &self.shared.volume_probe_cache.facts_for(&first.destination)) };
        if self.shared.worker_count_total.load(Ordering::Relaxed) > 1 {
            schedule_mixed_batch_for_media(&mut window, media, options.small_file_bytes as u64);
        }
        for item in &window {
            self.largest = self.largest.max(std::mem::size_of::<JobItem>() + item.source.capacity()
                + item.destination.capacity() + item.error_message.capacity());
        }
        let limit = (self.memory_limit / self.largest).min(4096);
        if limit == 0 { return false; }
        let mut items = window.into_iter();
        while items.len() > 0 {
            let count = items.len().min(limit);
            if !self.shared.queue.reserve_window(count, limit) { return false; }
            let chunk = items.by_ref().take(count).inspect(|job| {
                self.shared.total_files.fetch_add(1, Ordering::Relaxed);
                self.shared.total_bytes.fetch_add(job.size, Ordering::Relaxed);
            });
            self.shared.queue.push_owned(chunk);
        }
        true
    }

    /// Enumerates directly into bounded windows. Invoke from the scanner thread.
    pub fn scan(&mut self, source: &str, destination: &str) -> Result<(), String> {
        use crate::core::path_utils as paths;
        if paths::is_same_path(source, destination) || paths::is_destination_inside_source(source, destination)
            || paths::is_remote_url(source) || paths::is_remote_url(destination) {
            return Err(format!("Unsafe streaming destination for {source}"));
        }
        let options = self.shared.options_snapshot();
        let mut window = Vec::with_capacity(128);
        let mut issues = Vec::new();
        let mut next = self.next_id;
        let shared = self.shared;
        let ok = paths::scan_directory_with_policy_and_progress_impl(source, destination, JobKind::Copy,
            options.symlink_policy, &mut |item| {
                window.push(item);
                window.len() < 128 || self.submit(std::mem::replace(&mut window, Vec::with_capacity(128)))
            }, &mut next, Some(&shared.cancel_requested), &mut issues, None, options.large_fetch);
        self.next_id = next;
        if !ok || !issues.is_empty() || !self.submit(window) {
            return Err(issues.into_iter().next().unwrap_or_else(|| format!("Stopped while scanning {source}")));
        }
        Ok(())
    }

    pub fn finish(mut self) {
        self.finished = true;
        self.shared.queue.seal();
        self.shared.trigger_progress(true, 0, "", 0, 0);
    }

    pub fn fail(mut self, location: &str) {
        self.abort(location);
    }

    fn abort(&mut self, location: &str) {
        self.finished = true;
        if !self.shared.cancel_requested.load(Ordering::Acquire)
            && !self.shared.stop_on_error.swap(true, Ordering::AcqRel) {
            record_failure_detail(location, "Scan failed. Completed destinations have been retained.");
            self.shared.failed_files.fetch_add(1, Ordering::SeqCst);
            self.shared.queue.shutdown();
            self.shared.notify_queue_gates();
        }
    }
}

impl Drop for JobProducer<'_> {
    fn drop(&mut self) {
        if !self.finished { self.abort("Scanner disconnected"); }
    }
}


/// Copies an NTFS/ReFS sparse file by querying its allocated data extents
/// (`FSCTL_QUERY_ALLOCATED_RANGES`), marking the destination sparse (`FSCTL_SET_SPARSE`),
/// copying only allocated chunks, and setting the logical EOF so unallocated holes stay zero-cost.
fn try_copy_sparse_file(
    source_extended: &str,
    dest_extended: &str,
    file_size: u64,
    cancel: &AtomicBool,
) -> bool {
    use windows::Win32::Storage::FileSystem::{
        SetEndOfFile, SetFilePointerEx, FILE_BEGIN, FILE_FLAGS_AND_ATTRIBUTES,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    const FSCTL_QUERY_ALLOCATED_RANGES: u32 = 0x0009_40CF;
    const ERROR_MORE_DATA_CODE: u32 = 234;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileAllocatedRangeBuffer {
        file_offset: i64,
        length: i64,
    }

    let src_w = to_wide(source_extended);
    let dst_w = to_wide(dest_extended);

    let Ok(src_raw) = (unsafe {
        CreateFileW(
            wide_ptr(&src_w),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_SEQUENTIAL_SCAN.0),
            HANDLE::default(),
        )
    }) else {
        return false;
    };
    let src_h = ScopedHandle::new(src_raw);

    let Ok(dst_raw) = (unsafe {
        CreateFileW(
            wide_ptr(&dst_w),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            HANDLE::default(),
        )
    }) else {
        return false;
    };
    let dst_h = ScopedHandle::new(dst_raw);

    let mut returned = 0u32;
    let sparse_ok = unsafe {
        DeviceIoControl(
            dst_h.get(),
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    if !sparse_ok {
        return false;
    }

    // Set final logical file length first so trailing unallocated holes exist without writing zeros.
    if unsafe { SetFilePointerEx(dst_h.get(), file_size as i64, None, FILE_BEGIN) }.is_err()
        || unsafe { SetEndOfFile(dst_h.get()) }.is_err()
    {
        return false;
    }

    let mut query = FileAllocatedRangeBuffer {
        file_offset: 0,
        length: file_size as i64,
    };
    let mut ranges = vec![FileAllocatedRangeBuffer::default(); 64];
    let mut buf = vec![0u8; 256 * 1024];

    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let mut out_bytes = 0u32;
        let res = unsafe {
            DeviceIoControl(
                src_h.get(),
                FSCTL_QUERY_ALLOCATED_RANGES,
                Some(&query as *const _ as *const core::ffi::c_void),
                std::mem::size_of::<FileAllocatedRangeBuffer>() as u32,
                Some(ranges.as_mut_ptr() as *mut core::ffi::c_void),
                (ranges.len() * std::mem::size_of::<FileAllocatedRangeBuffer>()) as u32,
                Some(&mut out_bytes),
                None,
            )
        };
        let more_data = match res {
            Ok(()) => false,
            Err(_) => {
                if last_error_code() == ERROR_MORE_DATA_CODE {
                    true
                } else {
                    return false;
                }
            }
        };

        let count = (out_bytes as usize) / std::mem::size_of::<FileAllocatedRangeBuffer>();
        for r in &ranges[..count] {
            if r.length <= 0 {
                continue;
            }
            let offset = r.file_offset;
            let mut remaining = r.length as u64;
            if unsafe { SetFilePointerEx(src_h.get(), offset, None, FILE_BEGIN) }.is_err()
                || unsafe { SetFilePointerEx(dst_h.get(), offset, None, FILE_BEGIN) }.is_err()
            {
                return false;
            }
            while remaining > 0 {
                if cancel.load(Ordering::Acquire) {
                    return false;
                }
                let want = (remaining as usize).min(buf.len()) as u32;
                let mut got = 0u32;
                if unsafe { ReadFile(src_h.get(), Some(&mut buf[..want as usize]), Some(&mut got), None) }.is_err()
                    || got == 0
                {
                    return false;
                }
                let mut written_total = 0usize;
                while written_total < got as usize {
                    let mut wrote = 0u32;
                    if unsafe {
                        WriteFile(
                            dst_h.get(),
                            Some(&buf[written_total..got as usize]),
                            Some(&mut wrote),
                            None,
                        )
                    }
                    .is_err()
                        || wrote == 0
                    {
                        return false;
                    }
                    written_total += wrote as usize;
                }
                remaining -= got as u64;
            }
        }

        if !more_data || count == 0 {
            break;
        }
        let last = ranges[count - 1];
        let next_off = last.file_offset.saturating_add(last.length);
        if next_off >= file_size as i64 {
            break;
        }
        query.file_offset = next_off;
        query.length = (file_size as i64).saturating_sub(next_off);
    }
    true
}

/// Reject projections that would alias or overwrite each other on ordinary Windows volumes.
fn validate_destination_projection(
    items: &[JobItem],
    allow_exact_duplicate_files: bool,
) -> Result<(), String> {
    let mut destinations: HashMap<String, (&str, String, bool)> = HashMap::with_capacity(items.len());
    for item in items {
        if item.destination.is_empty() || is_remote_url(&item.destination) { continue; }
        let norm_str = strip_extended_prefix(&item.destination).replace('/', "\\");
        let trimmed = norm_str.trim_end_matches('\\').to_owned();
        let path = std::path::Path::new(&trimmed);
        for component in path.components() {
            if let std::path::Component::Normal(name) = component {
                let name = name.to_string_lossy();
                if !crate::core::preflight::validate_filename(&name).is_empty()
                    || name.eq_ignore_ascii_case(crate::platform::file_history::VERSION_DIRECTORY) {
                    return Err(format!("Invalid destination name {}", item.destination));
                }
            }
        }
        let key = trimmed.to_uppercase();
        if let Some((prev_src, prev_norm, prev_is_dir)) =
            destinations.insert(key, (item.source.as_str(), trimmed.clone(), item.is_directory))
        {
            if prev_is_dir != item.is_directory {
                return Err(format!("Conflicting destination {}", item.destination));
            }
            if !item.is_directory && prev_src != item.source.as_str() {
                let case_only_collision = prev_norm != trimmed;
                if case_only_collision || !allow_exact_duplicate_files {
                    return Err(format!("Conflicting destination {}", item.destination));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod small_file_turbo_tests {
    use super::*;

    #[test]
    fn small_file_turbo_scales_nvme_smb_remote_and_keeps_hdd_serial() {
        let ssd = VolumeFacts {
            disk_number: Some(0),
            is_rotational: Some(false),
            ..Default::default()
        };
        let ssd_d = VolumeFacts {
            disk_number: Some(1),
            is_rotational: Some(false),
            ..Default::default()
        };
        let hdd = VolumeFacts {
            disk_number: Some(2),
            is_rotational: Some(true),
            ..Default::default()
        };
        let smb = VolumeFacts {
            is_network: true,
            ..Default::default()
        };
        let auto_opts = CopyOptions {
            workers: 0,
            disk_aware_queue: true,
            hdd_mode: crate::platform::topology::HddMode::Auto,
            ..Default::default()
        };

        // NVMe SSD small-file batch scales to >= 16 workers
        assert!(
            resolve_queue_limit_ex(&ssd, &ssd_d, r"C:\a.txt", r"D:\a.txt", &auto_opts, true)
                >= AUTO_SSD_SMALL_FILE_LIMIT
        );
        // SMB/UNC small-file batch scales to 24 workers for high-RTT link saturation
        assert_eq!(
            resolve_queue_limit_ex(
                &ssd,
                &smb,
                r"C:\a.txt",
                r"\\100.73.53.46\photo\a.txt",
                &auto_opts,
                true,
            ),
            NETWORK_SMALL_FILE_LIMIT
        );
        // Remote site (FTPS/SFTP/WebDAV/NFS) small-file batch scales to 16 pooled sessions
        assert_eq!(
            resolve_queue_limit_ex(
                &ssd,
                &smb,
                r"C:\a.txt",
                "ftps://100.73.53.46:21/a.txt",
                &auto_opts,
                true,
            ),
            REMOTE_SMALL_FILE_LIMIT
        );
        // Spinning HDD stays strictly serial (1 worker) even in small-file turbo mode
        assert_eq!(
            resolve_queue_limit_ex(&ssd, &hdd, r"C:\a.txt", r"E:\a.txt", &auto_opts, true),
            1
        );

        // Batch detector requires >= 16 files and >= 70% <= 256 KiB
        let small_batch: Vec<JobItem> = (0..20)
            .map(|i| JobItem {
                id: i,
                size: 4096,
                ..Default::default()
            })
            .collect();
        assert!(is_small_file_batch(&small_batch, 256 * 1024));
        let large_batch: Vec<JobItem> = (0..20)
            .map(|i| JobItem {
                id: i,
                size: 10 * 1024 * 1024,
                ..Default::default()
            })
            .collect();
        assert!(!is_small_file_batch(&large_batch, 256 * 1024));
    }

    #[test]
    fn small_file_fast_path_overwrites_readonly_and_hidden_4kb_files_preserving_mtime() {
        use windows::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_READONLY,
        };

        let root = std::env::temp_dir().join(format!(
            "supercopy_ro_hidden_4kb_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let ro_src = src_dir.join("readonly_4kb.bin");
        let hi_src = src_dir.join("hidden_ro_4kb.bin");
        let ro_dst = dst_dir.join("readonly_4kb.bin");
        let hi_dst = dst_dir.join("hidden_ro_4kb.bin");

        let ro_payload = vec![0xA5u8; 4096];
        let hi_payload = vec![0x5Au8; 4096];
        std::fs::write(&ro_src, &ro_payload).unwrap();
        std::fs::write(&hi_src, &hi_payload).unwrap();
        // Pre-populate existing destination files with stale data AND Read-Only / Hidden flags
        // to force `CREATE_ALWAYS` overwrite retry!
        std::fs::write(&ro_dst, vec![0x11u8; 2048]).unwrap();
        std::fs::write(&hi_dst, vec![0x22u8; 2048]).unwrap();

        let set_attr = |p: &std::path::Path, flags: u32| {
            let wide = to_wide(&to_extended_path(&p.to_string_lossy()));
            unsafe {
                SetFileAttributesW(wide_ptr(&wide), FILE_FLAGS_AND_ATTRIBUTES(flags)).unwrap();
            }
        };
        set_attr(&ro_src, FILE_ATTRIBUTE_READONLY.0);
        set_attr(&hi_src, FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0);
        set_attr(&ro_dst, FILE_ATTRIBUTE_READONLY.0);
        set_attr(&hi_dst, FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0);

        let ro_src_mtime = std::fs::metadata(&ro_src).unwrap().modified().unwrap();
        let hi_src_mtime = std::fs::metadata(&hi_src).unwrap().modified().unwrap();

        let items = vec![
            JobItem {
                id: 1,
                source: ro_src.to_string_lossy().into_owned(),
                destination: ro_dst.to_string_lossy().into_owned(),
                size: 4096,
                ..Default::default()
            },
            JobItem {
                id: 2,
                source: hi_src.to_string_lossy().into_owned(),
                destination: hi_dst.to_string_lossy().into_owned(),
                size: 4096,
                ..Default::default()
            },
        ];
        let options = CopyOptions {
            transfer_mode: crate::core::types::TransferMode::CopyOverwrite,
            conflict: crate::core::types::ConflictPolicy::Overwrite,
            preserve_timestamps: true,
            preserve_attributes: true,
            preserve_ads: false,
            small_file_bytes: 256 * 1024,
            ..Default::default()
        };

        let mut engine = CopyEngine::new();
        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(
            engine.shared.completed_files.load(Ordering::SeqCst),
            2,
            "both Read-Only/Hidden 4KB overwrites must succeed"
        );
        assert_eq!(
            engine.shared.failed_files.load(Ordering::SeqCst),
            0,
            "no ERROR_ACCESS_DENIED or SetFileTime failures"
        );
        assert_eq!(std::fs::read(&ro_dst).unwrap(), ro_payload);
        assert_eq!(std::fs::read(&hi_dst).unwrap(), hi_payload);

        let get_attr = |p: &std::path::Path| -> u32 {
            let wide = to_wide(&to_extended_path(&p.to_string_lossy()));
            unsafe { GetFileAttributesW(wide_ptr(&wide)) }
        };
        assert_ne!(get_attr(&ro_dst) & FILE_ATTRIBUTE_READONLY.0, 0, "READONLY preserved");
        let hi_attrs = get_attr(&hi_dst);
        assert_ne!(hi_attrs & FILE_ATTRIBUTE_READONLY.0, 0, "READONLY preserved on hidden file");
        assert_ne!(hi_attrs & FILE_ATTRIBUTE_HIDDEN.0, 0, "HIDDEN preserved");

        assert_eq!(std::fs::metadata(&ro_dst).unwrap().modified().unwrap(), ro_src_mtime);
        assert_eq!(std::fs::metadata(&hi_dst).unwrap().modified().unwrap(), hi_src_mtime);

        // Clean up (clear READONLY first so remove_dir_all succeeds cleanly on Windows).
        for p in [&ro_src, &hi_src, &ro_dst, &hi_dst] {
            set_attr(p, FILE_ATTRIBUTE_NORMAL.0);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_encrypts_destination_when_passphrase_is_set() {
        let root = std::env::temp_dir().join(format!(
            "supercopy_enc_copy_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("secret.bin");
        let dst = root.join("secret.bin.enc");
        let dec = root.join("secret.dec");
        let payload = b"SuperCopy AES-256-GCM engine encryption test payload!".repeat(256);
        std::fs::write(&src, &payload).unwrap();

        let items = vec![JobItem {
            id: 1,
            source: src.to_string_lossy().into_owned(),
            destination: dst.to_string_lossy().into_owned(),
            size: payload.len() as u64,
            ..Default::default()
        }];
        let options = CopyOptions {
            transfer_mode: crate::core::types::TransferMode::CopyOverwrite,
            conflict: crate::core::types::ConflictPolicy::Overwrite,
            encrypt_passphrase: Some("hunter2-supercopy-test".to_owned()),
            preserve_ads: false,
            ..Default::default()
        };

        let mut engine = CopyEngine::new();
        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(engine.shared.completed_files.load(Ordering::SeqCst), 1);
        assert_eq!(engine.shared.failed_files.load(Ordering::SeqCst), 0);
        let raw_cipher = std::fs::read(&dst).unwrap();
        assert!(raw_cipher.starts_with(b"SCENC1"), "destination must be SCENC1 ciphertext");
        crate::core::encryption::decrypt_file(&dst, &dec, "hunter2-supercopy-test").unwrap();
        assert_eq!(std::fs::read(&dec).unwrap(), payload);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_delta_copy_updates_existing_file_and_applies_bandwidth_schedule() {
        let root = std::env::temp_dir().join(format!(
            "supercopy_delta_bw_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("large.bin");
        let dst = root.join("large_dst.bin");
        let mut old_data = vec![0x33u8; 320 * 1024];
        std::fs::write(&dst, &old_data).unwrap();
        // Modify a middle slice while keeping most blocks identical for rolling-delta reuse.
        for b in &mut old_data[128 * 1024..136 * 1024] {
            *b = 0xCC;
        }
        std::fs::write(&src, &old_data).unwrap();

        let mut schedule = crate::core::bandwidth_schedule::BandwidthSchedule::default();
        schedule.rules.push(crate::core::bandwidth_schedule::BandwidthRule::new(
            "Always50MB",
            0,
            0,
            0,
            0,
            crate::core::bandwidth_schedule::DAYS_ALL,
            50 * 1024 * 1024,
        ));

        let items = vec![JobItem {
            id: 1,
            source: src.to_string_lossy().into_owned(),
            destination: dst.to_string_lossy().into_owned(),
            size: old_data.len() as u64,
            ..Default::default()
        }];
        let options = CopyOptions {
            transfer_mode: crate::core::types::TransferMode::CopyOverwrite,
            conflict: crate::core::types::ConflictPolicy::Overwrite,
            enable_delta_copy: true,
            bandwidth_schedule: Some(schedule),
            preserve_ads: false,
            ..Default::default()
        };

        let mut engine = CopyEngine::new();
        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(engine.shared.completed_files.load(Ordering::SeqCst), 1);
        assert_eq!(engine.shared.failed_files.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read(&dst).unwrap(), old_data);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_preserves_ntfs_sparse_file_when_supported() {
        use std::io::{Seek, SeekFrom, Write};
        use windows::Win32::System::IO::DeviceIoControl;
        const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

        let root = std::env::temp_dir().join(format!(
            "supercopy_sparse_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("sparse.img");
        let dst = root.join("sparse_copy.img");

        let file_len: u64 = 2 * 1024 * 1024;
        {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&src)
                .unwrap();
            use std::os::windows::io::AsRawHandle;
            let mut returned = 0u32;
            let sparse_ok = unsafe {
                DeviceIoControl(
                    HANDLE(f.as_raw_handle()),
                    FSCTL_SET_SPARSE,
                    None,
                    0,
                    None,
                    0,
                    Some(&mut returned),
                    None,
                )
            }
            .is_ok();
            if !sparse_ok {
                let _ = std::fs::remove_dir_all(&root);
                return;
            }
            f.write_all(b"SPARSE_HEAD_MARKER").unwrap();
            f.seek(SeekFrom::Start(file_len - 18)).unwrap();
            f.write_all(b"SPARSE_TAIL_MARKER").unwrap();
            f.flush().unwrap();
        }

        let items = vec![JobItem {
            id: 1,
            source: src.to_string_lossy().into_owned(),
            destination: dst.to_string_lossy().into_owned(),
            size: file_len,
            ..Default::default()
        }];
        let options = CopyOptions {
            transfer_mode: crate::core::types::TransferMode::CopyOverwrite,
            conflict: crate::core::types::ConflictPolicy::Overwrite,
            preserve_sparse: true,
            preserve_ads: false,
            ..Default::default()
        };

        let mut engine = CopyEngine::new();
        assert!(engine.start(&items, &options));
        engine.wait();

        assert_eq!(engine.shared.completed_files.load(Ordering::SeqCst), 1);
        assert_eq!(engine.shared.failed_files.load(Ordering::SeqCst), 0);
        let dst_attrs = get_attributes(&dst.to_string_lossy());
        assert_ne!(
            dst_attrs & FILE_ATTRIBUTE_SPARSE_FILE.0,
            0,
            "destination should preserve FILE_ATTRIBUTE_SPARSE_FILE"
        );
        let copied = std::fs::read(&dst).unwrap();
        assert_eq!(copied.len() as u64, file_len);
        assert_eq!(&copied[..18], b"SPARSE_HEAD_MARKER");
        assert_eq!(&copied[1024 * 1024..1024 * 1024 + 16], &[0u8; 16]);
        assert_eq!(&copied[(file_len as usize - 18)..], b"SPARSE_TAIL_MARKER");

        let _ = std::fs::remove_dir_all(&root);
    }
}
