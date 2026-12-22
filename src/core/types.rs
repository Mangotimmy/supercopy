//! Core data types — faithful port of `src/core/JobItem.h`.
//!
//! Rust conventions used throughout the port:
//! - `String` holds every path and user-visible text (the Win32 layer converts to/from UTF-16
//!   at the API boundary, the same way the C++ code holds `std::wstring` at all layers).
//! - integers mirror the C++ field widths (`u64` for sizes/ids, `u32` for Win32 error codes).
//! - callbacks are shared (`Arc`) because the engine invokes them from several worker threads;
//!   they are `Send + Sync` for the same reason.

use std::sync::Arc;

/// Mutually exclusive user-visible lifecycle status for a transfer job (Single Source of Truth).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum JobStatus {
    #[default]
    Queued,
    Running,
    Paused,
    Completed,
    Failed {
        reason: String,
        failed_items: Vec<String>,
    },
    Canceled,
}

impl JobStatus {
    /// True while a transfer is actively executing or paused mid-flight.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }

    /// True when the job has reached a terminal outcome.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed { .. } | Self::Canceled)
    }

    /// True when the job ended with an error.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Returns the error reason if failed.
    pub fn failed_reason(&self) -> Option<&str> {
        match self {
            Self::Failed { reason, .. } => Some(reason.as_str()),
            _ => None,
        }
    }

    /// Returns the list of failed source paths if failed.
    pub fn failed_items(&self) -> &[String] {
        match self {
            Self::Failed { failed_items, .. } => failed_items.as_slice(),
            _ => &[],
        }
    }
}

/// Default `CopyOptions::workers`: auto-detect (`hardware_concurrency`, clamped 1..=32).
pub const DEFAULT_WORKERS: i32 = 0;
/// Default streaming buffer: 32 MiB (matches UI 16-256 MiB recommendation).
pub const DEFAULT_BUFFER_BYTES: usize = 32 * 1024 * 1024;
/// Default small-file fast-path threshold: 256 KiB (DESIGN.md section 7.3).
pub const DEFAULT_SMALL_FILE_BYTES: usize = 256 * 1024;
/// Lower clamp for `CopyOptions::buffer_bytes` (DESIGN.md section 6).
pub const MIN_BUFFER_BYTES: usize = 256 * 1024;
/// Upper clamp for `CopyOptions::buffer_bytes` (supports 16-256 MiB presets).
pub const MAX_BUFFER_BYTES: usize = 256 * 1024 * 1024;
/// Lower clamp for a non-zero `CopyOptions::io_unit_bytes` (same floor as the buffer).
pub const MIN_IO_UNIT_BYTES: usize = 256 * 1024;
/// Upper clamp for a non-zero `CopyOptions::io_unit_bytes` (matches the settings dialog's 64 MiB).
pub const MAX_IO_UNIT_BYTES: usize = 64 * 1024 * 1024;
/// Upper clamp for the worker count (DESIGN.md section 7.1).
pub const MAX_WORKERS: usize = 32;
/// Default retry count (DESIGN.md section 6).
pub const DEFAULT_RETRY_COUNT: i32 = 3;
/// Default retry backoff in milliseconds.
pub const DEFAULT_RETRY_DELAY_MS: u32 = 500;

/// Transfer mode (FastCopy parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransferMode {
    /// Copies only if the file does not exist at destination.
    DiffNoOverwrite,
    /// Copies if file does not exist or size/mtime differs (default).
    #[default]
    DiffSizeDate,
    /// Copies if file does not exist or source is newer.
    DiffNewer,
    /// Always copies all files, overwriting any existing destination files.
    CopyOverwrite,
    /// Only copies if file already exists at destination and size/date differs.
    ExistSizeDate,
    /// Only copies if file already exists at destination and source is newer.
    ExistNewer,
    /// Diff (Size/Date) + deletes destination files that do not exist in source.
    SyncSizeDate,
    /// Diff (Newer) + deletes destination files that do not exist in source.
    SyncNewer,
    /// Moves files to destination, overwriting existing files.
    MoveOverwrite,
    /// Moves files to destination only if they do not exist at destination.
    MoveNoOverwrite,
    /// Recursively deletes all files/directories specified in source.
    DeleteAll,
    /// Verifies cryptographic checksums without altering files.
    VerifyOnly,
}

impl TransferMode {
    /// True when the operation moves files (deleting source upon transfer).
    pub fn is_move(&self) -> bool {
        matches!(self, Self::MoveOverwrite | Self::MoveNoOverwrite)
    }

    /// True when the operation deletes destination files not present in source.
    pub fn is_sync(&self) -> bool {
        matches!(self, Self::SyncSizeDate | Self::SyncNewer)
    }

    /// True when the operation deletes source items.
    pub fn is_delete(&self) -> bool {
        matches!(self, Self::DeleteAll)
    }

    /// True when the operation only verifies integrity.
    pub fn is_verify(&self) -> bool {
        matches!(self, Self::VerifyOnly)
    }

    /// Display string matching FastCopy UI.
    pub fn label(&self) -> &'static str {
        match self {
            Self::DiffNoOverwrite => "Diff (No overwrite)",
            Self::DiffSizeDate => "Diff (Size/Date)",
            Self::DiffNewer => "Diff (Newer)",
            Self::CopyOverwrite => "Copy (Overwrite)",
            Self::ExistSizeDate => "Exist (Size/Date)",
            Self::ExistNewer => "Exist (Newer)",
            Self::SyncSizeDate => "Sync (Size/Date)",
            Self::SyncNewer => "Sync (Newer)",
            Self::MoveOverwrite => "Move (Overwrite)",
            Self::MoveNoOverwrite => "Move (No overwrite)",
            Self::DeleteAll => "Delete all",
            Self::VerifyOnly => "Verify",
        }
    }

    /// All modes in the order they appear in FastCopy's dropdown.
    pub const ALL: [Self; 12] = [
        Self::DiffNoOverwrite,
        Self::DiffSizeDate,
        Self::DiffNewer,
        Self::CopyOverwrite,
        Self::ExistSizeDate,
        Self::ExistNewer,
        Self::SyncSizeDate,
        Self::SyncNewer,
        Self::MoveOverwrite,
        Self::MoveNoOverwrite,
        Self::DeleteAll,
        Self::VerifyOnly,
    ];
}

/// What a job item does with its source (port of `JobKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum JobKind {
    /// Copy the source to the destination.
    #[default]
    Copy,
    /// Move the source to the destination.
    Move,
}

/// Per-item lifecycle (port of `ItemState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ItemState {
    /// Discovered but not yet handed to the engine.
    #[default]
    Pending,
    /// Enqueued in the worker queue.
    Queued,
    /// Currently streaming/copying.
    Copying,
    /// Paused mid-transfer.
    Paused,
    /// Completed successfully.
    Done,
    /// Terminal failure. `JobItem::error_code`/`error_message` explain why.
    Failed,
    /// Skipped by the conflict policy or because the source disappeared.
    Skipped,
    /// Cancelled by the user.
    Cancelled,
}

/// Conflict policy for an existing destination (port of `ConflictPolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ConflictPolicy {
    /// Replace the destination file.
    Overwrite,
    /// Replace only if source is newer or size differs; skip otherwise.
    OverwriteIfOlderOrDiff,
    /// Leave the destination untouched.
    Skip,
    /// Write to `name (1).ext`, `name (2).ext`, ...
    Rename,
    /// Ask the UI through a `ConflictCallback`.
    #[default]
    Ask,
}

/// Answer to an `Ask` conflict (port of `ConflictResolution`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictResolution {
    /// Replace the destination.
    Overwrite,
    /// Skip this item.
    Skip,
    /// Use the auto-generated renamed path.
    Rename,
    /// Abort the whole operation.
    Cancel,
}

/// Policy for handling symbolic links and NTFS junction points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SymlinkPolicy {
    /// Skip symbolic links and junction points to prevent loops.
    #[default]
    Skip,
    /// Recreate the link itself on destination without copying target data.
    CopyAsLink,
    /// Dereference the link and copy the actual file or directory contents.
    Follow,
}

impl SymlinkPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Skip => "Skip",
            Self::CopyAsLink => "CopyAsLink",
            Self::Follow => "Follow",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "skip" => Some(Self::Skip),
            "copyaslink" | "link" => Some(Self::CopyAsLink),
            "follow" => Some(Self::Follow),
            _ => None,
        }
    }
}

/// Action to perform upon transfer completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompletionAction {
    #[default]
    None,
    Notify,
    RunCommand,
    Sleep,
    Shutdown,
}

impl CompletionAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Notify => "Notify",
            Self::RunCommand => "RunCommand",
            Self::Sleep => "Sleep",
            Self::Shutdown => "Shutdown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "notify" => Some(Self::Notify),
            "runcommand" | "run_command" | "command" => Some(Self::RunCommand),
            "sleep" => Some(Self::Sleep),
            "shutdown" => Some(Self::Shutdown),
            _ => None,
        }
    }
}

/// One queued copy/move unit (port of `struct JobItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobItem {
    /// Stable id used by the UI to correlate status updates.
    pub id: u64,
    /// Source path.
    pub source: String,
    /// Destination path (the full destination file/directory path, not just the root).
    pub destination: String,
    /// Size in bytes (`0` for directories).
    pub size: u64,
    /// Copy or move.
    pub kind: JobKind,
    /// Current lifecycle state.
    pub state: ItemState,
    /// Bytes written so far (streaming path).
    pub bytes_transferred: u64,
    /// Win32 error code for `Failed` items (`0` otherwise).
    pub error_code: u32,
    /// Human-readable failure reason (already formatted by `core::handle`).
    pub error_message: String,
    /// True for directory items (created before their children).
    pub is_directory: bool,
    /// True when post-transfer / streaming verification succeeded.
    pub verified: bool,
}

impl Default for JobItem {
    fn default() -> Self {
        Self {
            id: 0,
            source: String::new(),
            destination: String::new(),
            size: 0,
            kind: JobKind::Copy,
            state: ItemState::Pending,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        }
    }
}

/// Engine options (port of `struct CopyOptions`). `Default` matches the C++ defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyOptions {
    /// Worker count; `0` means auto-detect (hardware concurrency clamped 1..=32).
    pub workers: i32,
    /// Streaming chunk size; clamped to 256 KiB..16 MiB by `effective_buffer_bytes`.
    pub buffer_bytes: usize,
    /// Files at or below this size use the `CopyFileEx` fast path.
    pub small_file_bytes: usize,
    /// Conflict policy for an existing destination.
    pub conflict: ConflictPolicy,
    /// Verify each copied file with SHA-256 after writing.
    pub verify: bool,
    /// Retry count for transient failures.
    pub retry_count: i32,
    /// Backoff between retries.
    pub retry_delay_ms: u32,
    /// Best-effort ACL copy (needs elevation; never aborts the job).
    pub preserve_acl: bool,
    /// Best-effort owner copy (needs elevation; never aborts the job).
    pub preserve_owner: bool,
    /// Restore creation/last-access/last-write times (default on).
    pub preserve_timestamps: bool,
    /// Restore file attributes (default on).
    pub preserve_attributes: bool,
    /// High-level transfer mode (FastCopy parity).
    pub transfer_mode: TransferMode,
    /// Enable Direct I/O (`FILE_FLAG_NO_BUFFERING`) for files at or above
    /// [`Self::direct_io_threshold_bytes`]. The engine aligns buffers, offsets and transfer
    /// lengths to the volume sector size and falls back to buffered I/O for the whole item when
    /// the volume cannot honour unbuffered alignment.
    pub direct_io: bool,
    /// Direct I/O file size threshold in bytes; smaller files always stay on the buffered path.
    pub direct_io_threshold_bytes: u64,
    /// Flush immediately with FILE_FLAG_WRITE_THROUGH.
    pub write_through: bool,
    /// Speed limit in bytes per second (0 = unlimited).
    pub speed_limit_bytes_per_sec: u64,
    /// Preserve NTFS Alternate Data Streams (ADS).
    pub preserve_ads: bool,
    /// Force overwrite destination read-only files.
    pub force_overwrite_readonly: bool,
    /// Symlink/junction handling policy.
    pub symlink_policy: SymlinkPolicy,
    /// Dry run / Listing mode: simulate transfer without modifying target disk.
    pub dry_run: bool,
    /// NonStop: continue processing remaining files when an item encounters an error.
    pub non_stop: bool,
    /// Filter: include files modified on or after this UTC timestamp.
    pub from_date_utc: Option<u64>,
    /// Filter: include files modified on or before this UTC timestamp.
    pub to_date_utc: Option<u64>,
    /// HDD topology mode (Auto, SameHdd, DiffHdd).
    pub hdd_mode: crate::platform::topology::HddMode,
    /// Custom renaming template (e.g. `"{name} ({num})"`).
    pub rename_template: String,
    /// Enable ReFS / Dev Drive Copy-on-Write Block Cloning.
    pub enable_block_cloning: bool,
    /// Action to take on verification failure (FastCopy parity).
    pub at_verify_error: VerifyErrorAction,
    /// FastCopy Low I/O: prioritize other applications.
    pub low_io: bool,
    /// Prevent OS standby/sleep during transfers via SetThreadExecutionState.
    pub prevent_sleep: bool,
    /// Wipe & Delete: overwrite file content with 0x00 before deletion (FastCopy parity).
    pub wipe_and_delete: bool,
    /// Skip creating empty directories if filtering is active (skip_empty_dir).
    pub skip_empty_dirs: bool,
    /// Serial move: delete each source file immediately after successful transfer.
    pub serial_move: bool,
    /// Sync delete first: prune orphan destination files before beginning copying.
    pub sync_delete_first: bool,
    /// Confirmation for the destructive [`Self::sync_delete_first`] prune.
    ///
    /// The engine only prunes the destination when this is `true`. The UI sets it after its
    /// "this may delete destination files" confirmation; an unattended run (scheduled job,
    /// `/job=` start, shell-verb run with no dialog) must leave it `false` so a Sync transfer can
    /// never delete destination data without consent.
    pub sync_delete_confirmed: bool,
    /// Pre-allocate destination file space before writing (reduces fragmentation).
    pub preallocate_space: bool,
    /// Extra tolerance (milliseconds) applied when comparing source/destination timestamps.
    pub timestamp_tolerance_ms: u32,
    /// Treat files whose timestamps differ by exactly 60 minutes as equal (DST grace time).
    pub dst_grace: bool,
    /// DST grace: 0 = never, 1 = only when the destination volume is FAT/exFAT, 2 = always.
    pub dst_mode: u8,

    // ---- I/O pipeline (FastCopy "I/O Settings") ----
    /// Size of one read/write unit in bytes (0 = use `buffer_bytes`).
    pub io_unit_bytes: usize,
    /// Number of I/O units in flight between the reader and the writer (1 = synchronous).
    pub overlap_io_num: u32,
    /// Never use the overlapped pipeline when the destination is a removable drive (SD cards).
    pub no_overlap_removable: bool,
    /// Pin worker threads to logical CPUs.
    pub cpu_affinity: CpuAffinity,

    // ---- Verify options ----
    /// Hash algorithm used for verification.
    pub hash_algo: crate::core::hash::HashAlgo,
    /// Perfect verify: re-read both source and destination (otherwise the source hash is taken
    /// while copying and only the destination is re-read).
    pub verify_perfect: bool,
    /// Stamp the destination with a 1980 timestamp until verification succeeds.
    pub timestamp_1980_until_verified: bool,
    /// A same-size destination dated 1980 skips the copy and goes straight to verification.
    pub resume_1980: bool,
    /// Write a `:sc_verify` alternate stream with the verification record.
    pub add_verify_info: bool,
    /// Record the source hash in the file log even when not verifying.
    pub log_src_hash: bool,
    /// Count verification bytes in the transfer rate.
    pub rate_includes_verify: bool,

    // ---- Parallel / drive topology ----
    /// Maximum number of simultaneously running transfers system-wide (0 = unlimited).
    pub max_procs: u32,
    /// Do not wait for other running transfers.
    pub no_wait_procs: bool,
    /// Drive letters that always run in parallel (e.g. `CE`).
    pub parallel_drives: String,
    /// Manual physical drive groups (e.g. `CD,EF`).
    pub drive_groups: String,
    /// Network drive grouping: 0 = same share, 1 = same server, 2 = all UNC.
    pub unc_policy: u8,

    // ---- Copy / Move / Delete extras ----
    /// Open the destination with `FILE_SHARE_WRITE`.
    pub shared_open_dest: bool,
    /// Re-create NTFS hard links instead of copying each link's data again.
    pub reproduce_hardlink: bool,
    /// When source parent == destination, copy to a modified name instead of failing.
    pub modified_name_same_dir: bool,
    /// Move (Overwrite) behaves like Move (Size/Date): identical destinations are not rewritten.
    pub move_size_date: bool,
    /// Move one by one: force verification before the source is deleted.
    pub move_verify: bool,
    /// Delete mode: also try to remove directories when a filter is active.
    pub delete_dirs_with_filter: bool,
    /// Wipe & Delete uses the NSA 3-pass method (random, random, zero).
    pub nsa_wipe: bool,

    // ---- Reporting ----
    /// Minimum interval between progress callbacks in milliseconds.
    pub progress_interval_ms: u32,
    /// File log path for per-file hash records / errors (empty = disabled).
    pub file_log_path: String,
    /// Write failed items to the file log.
    pub error_log: bool,
    /// Log ACL copy failures.
    pub log_acl_errors: bool,
    /// Log alternate-stream failures.
    pub log_ads_errors: bool,
    /// Use `FIND_FIRST_EX_LARGE_FETCH` when listing directories.
    pub large_fetch: bool,
    pub enhanced_media: bool,
    /// Pre-scan the source tree before the run to produce accurate file/byte totals.
    pub estimate_mode: bool,
    /// Master switch for the per-file transfer log (`file_log_path` must also be set).
    pub file_log_enabled: bool,
    /// File-log verbosity: 0 = errors only, 1 = one line per file, 2 = verbose (hashes/extras).
    pub log_verbosity: u8,
    /// Keep at most this many log lines (0 = unlimited).
    pub history_count: u32,
    /// Optional path to a crash-safe resume journal (Feature #1). When set, completed items are
    /// checkpointed on disk, skipped on restart after a crash/kill, and the journal is removed on
    /// clean completion.
    pub resume_journal_path: Option<String>,
    /// Optional path to an undo/rollback transaction log (Feature #5). When set, reversible
    /// operations (`CreatedFile`, `CreatedDir`, `MovedFile`) are recorded for rollback.
    pub undo_log_path: Option<String>,
    /// Group items targeting the same physical drive/mount to run sequentially while
    /// parallelizing across distinct drives.
    pub disk_aware_queue: bool,
    /// True when the directory scanner reported unreadable/partial folders; Sync refuses to prune
    /// destination orphans when set so an SMB/permission glitch can never wipe existing backups.
    pub scan_had_issues: bool,
    /// Optional filter propagated to Sync orphan pruning so excluded destination files are never
    /// deleted as orphans.
    pub sync_filter: Option<crate::core::filter::FileFilter>,
    /// Policy for Windows cloud-storage online-only placeholders (OneDrive/iCloud/Dropbox
    /// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `FILE_ATTRIBUTE_RECALL_ON_OPEN`).
    pub cloud_placeholder_policy: CloudPlaceholderPolicy,
    /// When `true`, `DeleteAll` moves local files to the Windows Recycle Bin instead of deleting permanently.
    pub use_recycle_bin: bool,
    /// Preserve NTFS/ReFS sparse file allocated ranges so sparse VM images do not expand to full size.
    pub preserve_sparse: bool,
    /// Use rsync-style rolling delta block copy when overwriting large existing local files.
    pub enable_delta_copy: bool,
    /// Optional passphrase for `SCENC1` AES-256-GCM destination encryption.
    pub encrypt_passphrase: Option<String>,
    /// Optional time-of-day bandwidth schedule evaluated dynamically during transfers.
    pub bandwidth_schedule: Option<crate::core::bandwidth_schedule::BandwidthSchedule>,
}

/// How the engine handles cloud-storage online-only placeholder files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudPlaceholderPolicy {
    /// Open normally (lets the cloud provider hydrate/download on demand).
    #[default]
    Hydrate,
    /// Skip online-only placeholders without triggering cloud downloads.
    Skip,
    /// Fail the item immediately without triggering cloud downloads.
    Fail,
}

impl CloudPlaceholderPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hydrate => "hydrate",
            Self::Skip => "skip",
            Self::Fail => "fail",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Self::Skip,
            "fail" => Self::Fail,
            _ => Self::Hydrate,
        }
    }
}

/// Logical-CPU pinning mode (FastCopy "CPU Settings").
///
/// Honest scope note: each worker copies one file with a single thread (read and write happen on
/// that thread), so "reader/writer affinity" cannot be split in this engine. What the setting
/// actually does is pin every worker thread:
///
/// * [`Self::OneCpu`] — every worker is pinned to the **same** logical CPU (CPU 0 of the process
///   mask). Useful for benchmarking a single-core path, not for throughput.
/// * [`Self::SeparateCpu`] — workers are spread over the CPUs the process may use
///   (`worker N → CPU N mod available`), so parallel files land on different cores.
///
/// A mask the OS refuses (restricted job object) is not counted in
/// [`crate::core::engine::OverlappedIoStats::affinity_threads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuAffinity {
    /// Let the OS scheduler decide.
    None,
    /// Every worker is pinned to the same logical CPU.
    OneCpu,
    /// Workers are spread across the logical CPUs the process may use.
    #[default]
    SeparateCpu,
}

impl CpuAffinity {
    pub fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OneCpu => "one",
            Self::SeparateCpu => "separate",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "one" => Self::OneCpu,
            _ => Self::SeparateCpu,
        }
    }
}

/// Action to take when cryptographic verification fails (FastCopy parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyErrorAction {
    #[default]
    RenameErrorFile,
    DeleteDestFile,
    Timestamp1980,
    NoAction,
}

impl VerifyErrorAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RenameErrorFile => "rename",
            Self::DeleteDestFile => "delete",
            Self::Timestamp1980 => "timestamp1980",
            Self::NoAction => "none",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "delete" => Self::DeleteDestFile,
            "timestamp1980" => Self::Timestamp1980,
            "none" | "noaction" => Self::NoAction,
            _ => Self::RenameErrorFile,
        }
    }
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            workers: DEFAULT_WORKERS,
            buffer_bytes: DEFAULT_BUFFER_BYTES,
            small_file_bytes: DEFAULT_SMALL_FILE_BYTES,
            conflict: ConflictPolicy::Ask,
            verify: false,
            retry_count: DEFAULT_RETRY_COUNT,
            retry_delay_ms: DEFAULT_RETRY_DELAY_MS,
            preserve_acl: false,
            preserve_owner: false,
            preserve_timestamps: true,
            preserve_attributes: true,
            transfer_mode: TransferMode::DiffSizeDate,
            direct_io: false,
            direct_io_threshold_bytes: 16 * 1024 * 1024,
            write_through: false,
            speed_limit_bytes_per_sec: 0,
            preserve_ads: false,
            force_overwrite_readonly: true,
            symlink_policy: SymlinkPolicy::Skip,
            dry_run: false,
            non_stop: false,
            from_date_utc: None,
            to_date_utc: None,
            hdd_mode: crate::platform::topology::HddMode::Auto,
            rename_template: "{name} ({num})".to_owned(),
            enable_block_cloning: true,
            at_verify_error: VerifyErrorAction::RenameErrorFile,
            low_io: false,
            prevent_sleep: true,
            wipe_and_delete: false,
            skip_empty_dirs: false,
            serial_move: false,
            sync_delete_first: false,
            sync_delete_confirmed: false,
            preallocate_space: false,
            timestamp_tolerance_ms: 0,
            dst_grace: false,
            dst_mode: 0,
            io_unit_bytes: 0,
            overlap_io_num: 1,
            no_overlap_removable: true,
            cpu_affinity: CpuAffinity::None,
            hash_algo: crate::core::hash::HashAlgo::Sha256,
            verify_perfect: true,
            timestamp_1980_until_verified: false,
            resume_1980: false,
            add_verify_info: false,
            log_src_hash: false,
            rate_includes_verify: false,
            max_procs: 0,
            no_wait_procs: false,
            parallel_drives: String::new(),
            drive_groups: String::new(),
            unc_policy: 0,
            shared_open_dest: false,
            reproduce_hardlink: false,
            modified_name_same_dir: false,
            move_size_date: false,
            move_verify: false,
            delete_dirs_with_filter: false,
            nsa_wipe: false,
            progress_interval_ms: 50,
            file_log_path: String::new(),
            error_log: false,
            log_acl_errors: false,
            log_ads_errors: false,
            large_fetch: true,
            enhanced_media: false,
            estimate_mode: false,
            file_log_enabled: false,
            log_verbosity: 1,
            history_count: 1000,
            resume_journal_path: None,
            undo_log_path: None,
            disk_aware_queue: true,
            scan_had_issues: false,
            sync_filter: None,
            cloud_placeholder_policy: CloudPlaceholderPolicy::Hydrate,
            use_recycle_bin: false,
            preserve_sparse: true,
            enable_delta_copy: false,
            encrypt_passphrase: None,
            bandwidth_schedule: None,
        }
    }
}

impl CopyOptions {
    /// Chunk size used by the worker's read/write buffer.
    ///
    /// Documented rule (FastCopy "I/O Settings"): `io_unit_bytes == 0` means "use the buffer
    /// size", so it resolves through [`Self::effective_buffer_bytes`] (256 KiB..16 MiB clamp);
    /// a non-zero I/O unit wins and is itself clamped to 256 KiB..64 MiB so a hand-edited
    /// settings file cannot allocate absurd buffers. This is the single helper every engine
    /// buffer allocation must go through.
    pub fn io_chunk_bytes(&self) -> usize {
        if self.io_unit_bytes > 0 {
            self.io_unit_bytes
                .clamp(MIN_IO_UNIT_BYTES, MAX_IO_UNIT_BYTES)
        } else {
            self.effective_buffer_bytes()
        }
    }
    /// Worker count clamped to 1..=32; `0` resolves to the hardware concurrency (fallback 4),
    /// exactly like `CopyOptions::GetEffectiveWorkers` in C++.
    pub fn effective_workers(&self) -> usize {
        let requested = if self.workers <= 0 {
            std::thread::available_parallelism()
                .map(|value| value.get() as i32)
                .unwrap_or(4)
        } else {
            self.workers
        };
        requested.clamp(1, MAX_WORKERS as i32) as usize
    }

    /// Chunk size clamped to 256 KiB..16 MiB, exactly like `GetEffectiveBufferBytes` in C++.
    pub fn effective_buffer_bytes(&self) -> usize {
        self.buffer_bytes.clamp(MIN_BUFFER_BYTES, MAX_BUFFER_BYTES)
    }
}

/// Aggregate progress snapshot handed to `ProgressCallback` (port of `struct CopyProgress`).
#[derive(Debug, Clone, PartialEq)]
pub struct CopyProgress {
    /// False while a streaming producer is still discovering items.
    pub scan_complete: bool,
    /// File-rate EMA including tiny and zero-length files.
    pub current_files_per_sec: f64,
    /// Total files in the current run.
    pub total_files: u64,
    /// Files finished successfully.
    pub completed_files: u64,
    /// Files that failed.
    pub failed_files: u64,
    /// Files skipped by the conflict policy.
    pub skipped_files: u64,
    /// Total bytes in the current run.
    pub total_bytes: u64,
    /// Bytes copied so far.
    pub completed_bytes: u64,
    /// Rolling (about one second) throughput in bytes per second.
    pub current_speed_bps: f64,
    /// Remaining seconds; negative while unknown.
    pub eta_seconds: f64,
    /// Id of the file currently being copied.
    pub current_file_id: u64,
    /// Display name of the file currently being copied.
    pub current_file_name: String,
    /// Bytes of the current file written so far.
    pub current_file_bytes: u64,
    /// Size of the current file.
    pub current_file_size: u64,
}

impl Default for CopyProgress {
    fn default() -> Self {
        Self {
            scan_complete: true,
            current_files_per_sec: 0.0,
            total_files: 0,
            completed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            total_bytes: 0,
            completed_bytes: 0,
            current_speed_bps: 0.0,
            eta_seconds: 0.0,
            current_file_id: 0,
            current_file_name: String::new(),
            current_file_bytes: 0,
            current_file_size: 0,
        }
    }
}

/// Throttled aggregate progress callback (invoked on worker threads; <= 20 Hz by contract).
pub type ProgressCallback = Arc<dyn Fn(&CopyProgress) + Send + Sync + 'static>;

/// Per-item status callback (invoked on worker threads).
pub type ItemStatusCallback = Arc<dyn Fn(&JobItem) + Send + Sync + 'static>;

/// Conflict callback used when `ConflictPolicy::Ask` is selected. `existing_destination` is the
/// path that already exists (the item destination in the common case).
pub type ConflictCallback =
    Arc<dyn Fn(&JobItem, &str) -> ConflictResolution + Send + Sync + 'static>;
