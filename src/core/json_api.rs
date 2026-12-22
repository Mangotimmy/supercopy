//! Headless JSON Progress & Exit-Code API (Feature #13).
//!
//! Emits structured newline-delimited JSON (NDJSON) events for scripting, CI pipelines, and
//! external automation without pulling in any third-party serialization crate.

use std::io::Write;

use crate::core::diff_preview::DiffPreview;
use crate::core::journal::json_escape;
use crate::core::remote::mask_url_password;
use crate::core::state_machine::EngineState;
use crate::core::types::{CopyProgress, ItemState, JobItem};

/// Documented deterministic exit codes for headless/scripted SuperCopy runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HeadlessExitCode {
    /// Transfer or verification completed cleanly.
    Success = 0,
    /// Runtime, I/O, or transport failure.
    RuntimeError = 1,
    /// Checksum verification or bit-rot scrub mismatch.
    VerificationMismatch = 2,
    /// Run was cancelled by user or signal.
    Cancelled = 3,
    /// Pre-flight safety check failed (e.g. insufficient free disk space).
    PreflightFailed = 4,
    /// Blocked by agent safety policy (e.g. path escaped `--root` / `SUPERCOPY_AGENT_ROOT` jail).
    PolicyBlocked = 5,
}

impl HeadlessExitCode {
    pub fn from_engine_state(state: EngineState, failed_files: u64) -> Self {
        match state {
            EngineState::Completed if failed_files == 0 => Self::Success,
            EngineState::Cancelled => Self::Cancelled,
            _ => Self::RuntimeError,
        }
    }
}

/// Formats a `started` NDJSON event line.
pub fn format_started_event(total_items: usize, total_bytes: u64, mode: &str) -> String {
    format!(
        "{{\"event\":\"started\",\"total_items\":{total_items},\"total_bytes\":{total_bytes},\"mode\":\"{}\"}}",
        json_escape(mode)
    )
}

/// Formats a `progress` NDJSON event line.
pub fn format_progress_event(p: &CopyProgress) -> String {
    let pct = if p.total_bytes > 0 {
        ((p.completed_bytes.min(p.total_bytes) as f64 / p.total_bytes as f64) * 100.0).min(100.0)
    } else if p.total_files > 0 {
        ((p.completed_files.saturating_add(p.skipped_files).min(p.total_files) as f64 / p.total_files as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    format!(
        "{{\"event\":\"progress\",\"completed_files\":{},\"total_files\":{},\"failed_files\":{},\"skipped_files\":{},\"completed_bytes\":{},\"total_bytes\":{},\"percent\":{},\"scan_complete\":{},\"files_per_sec\":{:.1},\"bytes_per_sec\":{:.1},\"current_file\":\"{}\"}}",
        p.completed_files,
        p.total_files,
        p.failed_files,
        p.skipped_files,
        p.completed_bytes,
        p.total_bytes,
        if p.scan_complete { format!("{pct:.2}") } else { "null".into() },
        p.scan_complete,
        p.current_files_per_sec,
        p.current_speed_bps,
        json_escape(&mask_url_password(&p.current_file_name))
    )
}

/// Formats a per-item terminal/status NDJSON event line.
pub fn format_item_event(item: &JobItem) -> String {
    let state = match item.state {
        ItemState::Pending => "pending",
        ItemState::Queued => "queued",
        ItemState::Copying => "copying",
        ItemState::Paused => "paused",
        ItemState::Done => "done",
        ItemState::Failed => "failed",
        ItemState::Skipped => "skipped",
        ItemState::Cancelled => "cancelled",
    };
    format!(
        "{{\"event\":\"item\",\"id\":{},\"state\":\"{}\",\"source\":\"{}\",\"destination\":\"{}\",\"bytes\":{},\"error_code\":{},\"error\":\"{}\"}}",
        item.id,
        state,
        json_escape(&mask_url_password(&item.source)),
        json_escape(&mask_url_password(&item.destination)),
        item.bytes_transferred,
        item.error_code,
        json_escape(&mask_url_password(&item.error_message))
    )
}

/// Formats a `diff_preview` NDJSON event line.
pub fn format_diff_preview_event(preview: &DiffPreview) -> String {
    format!("{{\"event\":\"diff_preview\",\"preview\":{}}}", preview.to_json())
}

/// Formats a `network_state` NDJSON event line (`online = false` => auto-paused).
pub fn format_network_event(online: bool, target: &str) -> String {
    format!(
        "{{\"event\":\"network\",\"online\":{},\"target\":\"{}\"}}",
        online,
        json_escape(&mask_url_password(target))
    )
}

/// Formats a `completed` NDJSON event line.
pub fn format_completed_event(
    state: EngineState,
    progress: &CopyProgress,
    exit_code: HeadlessExitCode,
) -> String {
    let state_str = match state {
        EngineState::Completed => "completed",
        EngineState::Cancelled => "cancelled",
        EngineState::Failed => "failed",
        _ => "stopped",
    };
    format!(
        "{{\"event\":\"completed\",\"state\":\"{}\",\"exit_code\":{},\"completed_files\":{},\"failed_files\":{},\"skipped_files\":{},\"completed_bytes\":{}}}",
        state_str,
        exit_code as u8,
        progress.completed_files,
        progress.failed_files,
        progress.skipped_files,
        progress.completed_bytes
    )
}

/// Writes one NDJSON line to `writer` and flushes immediately.
pub fn emit_line<W: Write>(writer: &mut W, json_line: &str) -> std::io::Result<()> {
    writeln!(writer, "{json_line}")?;
    writer.flush()
}
