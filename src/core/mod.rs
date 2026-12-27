//! UI-free core engine (port of `src/core/`).
//!
//! Invariants inherited from DESIGN.md section 6/21 and AGENTS.md:
//! - no window, Direct2D, DirectWrite or UI-thread calls live in this module tree;
//! - all progress crosses to the UI through callbacks (the UI layer marshals them to
//!   `PostMessage`, exactly like the C++ implementation);
//! - the module tree below is fixed by the Phase 0 scaffold; implement inside the files.

pub mod archive;
pub mod transfer_source;
pub mod bandwidth_schedule;
pub mod browser;
pub mod conflict;
pub mod crypto_hash;
pub mod dedupe;
pub mod delta_copy;
pub mod diff_preview;
pub mod encryption;
pub mod engine;
pub mod fastcdc;
pub mod filter;
pub mod fs_extra;
pub mod handle;
pub mod hash;
pub mod iso_writer;
pub mod journal;
pub mod json_api;
pub mod manifest;
pub mod metadata;
pub mod path_utils;
pub mod preflight;
pub mod priority_queue;
pub mod queue;
pub mod rate_limiter;
pub mod relay;
pub mod remote;
pub mod rename;
pub mod report;
pub mod retry_policy;
pub mod sfx;
pub mod simd;
pub mod smart_filter;
pub mod space_runway;
pub mod state_machine;
pub mod transfer_log;
pub mod types;
pub mod undo;
pub mod user_validation;

pub use engine::CopyEngine;
pub use filter::FileFilter;
pub use rename::{format_rename_template, generate_unique_renamed_path};
pub use state_machine::{EngineState, StateChangeCallback, StateMachineHarness};
pub use types::{
    CompletionAction, ConflictCallback, ConflictPolicy, ConflictResolution, CopyOptions,
    CopyProgress, CpuAffinity, ItemState, ItemStatusCallback, JobItem, JobKind, JobStatus,
    ProgressCallback, SymlinkPolicy, TransferMode,
};
