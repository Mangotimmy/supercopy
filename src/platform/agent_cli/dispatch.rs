//! Unified Agent CLI & MCP Command Dispatcher (`src/platform/agent_cli/dispatch.rs`).
//!
//! Executes all 22 SuperCopy agent commands under [`AgentSafetyPolicy`] and emits structured
//! [`JsonVal`] results + optional NDJSON streaming progress events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::core::archive::{compress_directory_to_zip, ZipCompression};
use crate::core::browser::{list_local_dir, system_time_to_unix};
use crate::core::dedupe::{dedupe_directories, DedupeOptions};
use crate::core::diff_preview::compute_diff_preview_for_sources;
use crate::core::engine::CopyEngine;
use crate::core::fastcdc::{apply_fastcdc_delta, plan_fastcdc_delta, FastCdcConfig};
use crate::core::hash::HashAlgo;
use crate::core::iso_writer::{create_iso_image, inspect_iso_image, IsoOptions};
use crate::core::json_api::{format_progress_event, HeadlessExitCode};
use crate::core::manifest::{create_manifest, scrub_manifest};
use crate::core::path_utils::scan_directory;
use crate::core::preflight::run_preflight_check;
use crate::core::sfx::{create_sfx_executable, extract_sfx_executable};
use crate::core::state_machine::EngineState;
use crate::core::types::{CopyOptions, CopyProgress, JobItem, JobKind, TransferMode};
use crate::core::undo::rollback_transaction;
use crate::net_transfer::clipboard_portal::ClipboardPayload;
use crate::net_transfer::discovery::{
    create_discovery_udp_socket, decode_discovery_beacon,
};
use crate::net_transfer::multipath_nic::enumerate_multipath_nics;
use crate::net_transfer::share_code::{
    receive_via_share_code_persistent_with_clipboard, receive_via_share_code_with_status,
    start_persistent_share_sender_v3, start_wan_persistent_share_sender_with_relay,
    PersistentSenderOptions, ShareCodeEvent, ShareTransportMode,
};
use crate::net_transfer::udp_transport::LanTransferConfig;
use crate::net_transfer::webdav_mount::{
    VirtualFileBacking, VirtualMountEntry, WebDavLoopbackServer,
};
use crate::platform::agent_cli::json_val::{parse_json, JsonVal};
use crate::platform::agent_cli::safety::{AgentSafetyPolicy, DestructiveDecision};
use crate::platform::ioring_rio::{probe_ioring_capabilities, probe_winsock_rio};
use crate::platform::jobs::load_jobs;

/// Structured outcome of executing one agent command.
#[derive(Debug, Clone)]
pub struct AgentOutcome {
    pub command: String,
    pub ok: bool,
    pub exit_code: HeadlessExitCode,
    pub dry_run: bool,
    pub elapsed_ms: u64,
    pub data: JsonVal,
    pub error: Option<String>,
    pub human_summary: String,
}

impl AgentOutcome {
    pub fn to_envelope_json(&self) -> JsonVal {
        let mut fields = vec![
            ("ok", JsonVal::Bool(self.ok)),
            ("command", JsonVal::str_val(&self.command)),
            ("exit_code", JsonVal::UInt(self.exit_code as u8 as u64)),
            ("dry_run", JsonVal::Bool(self.dry_run)),
            ("elapsed_ms", JsonVal::UInt(self.elapsed_ms)),
            ("data", self.data.clone()),
        ];
        if let Some(ref err) = self.error {
            fields.push(("error", JsonVal::str_val(err)));
        }
        JsonVal::obj(fields)
    }

    fn err(command: &str, exit_code: HeadlessExitCode, msg: impl Into<String>, started: Instant) -> Self {
        let message = msg.into();
        Self {
            command: command.to_string(),
            ok: false,
            exit_code,
            dry_run: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
            data: JsonVal::Null,
            error: Some(message.clone()),
            human_summary: format!("ERROR [{command}]: {message}"),
        }
    }

    fn ok(
        command: &str,
        dry_run: bool,
        data: JsonVal,
        human_summary: impl Into<String>,
        started: Instant,
    ) -> Self {
        Self {
            command: command.to_string(),
            ok: true,
            exit_code: HeadlessExitCode::Success,
            dry_run,
            elapsed_ms: started.elapsed().as_millis() as u64,
            data,
            error: None,
            human_summary: human_summary.into(),
        }
    }
}

/// Typed agent command variants (1:1 mapped to both CLI subcommands and MCP tools).
#[derive(Debug, Clone)]
pub enum AgentCommand {
    Copy {
        sources: Vec<String>,
        dest: String,
        mode: String, // diff | overwrite | sync
        verify: bool,
    },
    Move {
        sources: Vec<String>,
        dest: String,
        no_overwrite: bool,
        verify: bool,
    },
    Sync {
        sources: Vec<String>,
        dest: String,
        mirror: bool,
        verify: bool,
    },
    Delete {
        sources: Vec<String>,
    },
    Diff {
        sources: Vec<String>,
        dest: String,
        mode: String,
    },
    Preflight {
        sources: Vec<String>,
        dest: String,
    },
    Verify {
        path: String,
        create_manifest: Option<String>,
        scrub_manifest: Option<String>,
    },
    Dedupe {
        sources: Vec<String>,
    },
    FastCdc {
        old_file: String,
        new_file: String,
        out_file: Option<String>,
        avg_bits: u32,
    },
    Undo {
        log_path: String,
    },
    List {
        path: String,
        limit: usize,
    },
    Stat {
        path: String,
    },
    PackSfx {
        sources: Vec<String>,
        out_exe: String,
        skip_build_caches: bool,
    },
    ExtractArchive { archive: String, dest: String },
    ExtractSfx {
        sfx_exe: String,
        dest: String,
    },
    PackIso {
        sources: Vec<String>,
        out_iso: String,
        label: String,
        skip_build_caches: bool,
    },
    InspectIso {
        iso_path: String,
    },
    PackZip {
        source_dir: String,
        out_zip: String,
        store: bool,
    },
    MountWebDav {
        sources: Vec<String>,
        timeout_secs: u64,
    },
    Share {
        sources: Vec<String>,
        timeout_secs: u64,
        skip_build_caches: bool,
        lan_only: bool,
    },
    Receive {
        code: String,
        dest: String,
        streams: usize,
    },
    LanPeers {
        timeout_secs: u64,
    },
    ClipboardPush {
        code: String,
        text: String,
        timeout_secs: u64,
    },
    Jobs {
        run_name: Option<String>,
    },
    Diagnostics,
    Schema,
    McpConfig {
        root_jail: Option<String>,
    },
}

/// Executes one [`AgentCommand`] under [`AgentSafetyPolicy`].
/// `on_event` receives optional NDJSON lines when streaming progress is enabled.
pub fn execute_command(
    cmd: AgentCommand,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
) -> AgentOutcome {
    let started = Instant::now();
    match cmd {
        AgentCommand::Copy {
            sources,
            dest,
            mode,
            verify,
        } => exec_copy_like("copy", sources, dest, &mode, false, verify, policy, on_event, started),
        AgentCommand::Move {
            sources,
            dest,
            no_overwrite,
            verify,
        } => exec_copy_like(
            "move",
            sources,
            dest,
            if no_overwrite { "move-no-overwrite" } else { "move" },
            true,
            verify,
            policy,
            on_event,
            started,
        ),
        AgentCommand::Sync {
            sources,
            dest,
            mirror,
            verify,
        } => exec_copy_like(
            "sync",
            sources,
            dest,
            if mirror { "sync" } else { "diff" },
            false,
            verify,
            policy,
            on_event,
            started,
        ),
        AgentCommand::Delete { sources } => exec_delete(sources, policy, on_event, started),
        AgentCommand::Diff {
            sources,
            dest,
            mode,
        } => exec_diff(sources, dest, &mode, policy, started),
        AgentCommand::Preflight { sources, dest } => exec_preflight(sources, dest, policy, started),
        AgentCommand::Verify {
            path,
            create_manifest: create_p,
            scrub_manifest: scrub_p,
        } => exec_verify(path, create_p, scrub_p, policy, started),
        AgentCommand::Dedupe { sources } => exec_dedupe(sources, policy, started),
        AgentCommand::FastCdc {
            old_file,
            new_file,
            out_file,
            avg_bits,
        } => exec_fastcdc(old_file, new_file, out_file, avg_bits, policy, started),
        AgentCommand::Undo { log_path } => exec_undo(log_path, policy, started),
        AgentCommand::List { path, limit } => exec_list(path, limit, policy, started),
        AgentCommand::Stat { path } => exec_stat(path, policy, started),
        AgentCommand::PackSfx {
            sources,
            out_exe,
            skip_build_caches,
        } => exec_pack_sfx(sources, out_exe, skip_build_caches, policy, started),
        AgentCommand::ExtractArchive { archive, dest } => {
            let result = (|| -> Result<usize, String> {
                if archive.is_empty() || dest.is_empty() { return Err("extract needs --archive and --dest".into()); }
                let src = policy.validate_path(Path::new(&archive))?;
                let dst = policy.validate_path(Path::new(&dest))?;
                if policy.dry_run { return Ok(0); }
                crate::core::transfer_source::extract_archive(&src, &dst, Default::default()).map(|v| v.len())
            })();
            match result {
                Ok(n) => AgentOutcome::ok("extract", policy.dry_run, JsonVal::obj(vec![
                    ("entries", JsonVal::UInt(n as u64))]), format!("Extracted {n} entries"), started),
                Err(e) => AgentOutcome::err("extract", HeadlessExitCode::RuntimeError, e, started),
            }
        }
        AgentCommand::ExtractSfx { sfx_exe, dest } => exec_extract_sfx(sfx_exe, dest, policy, started),
        AgentCommand::PackIso {
            sources,
            out_iso,
            label,
            skip_build_caches,
        } => exec_pack_iso(sources, out_iso, label, skip_build_caches, policy, started),
        AgentCommand::InspectIso { iso_path } => exec_inspect_iso(iso_path, policy, started),
        AgentCommand::PackZip {
            source_dir,
            out_zip,
            store,
        } => exec_pack_zip(source_dir, out_zip, store, policy, started),
        AgentCommand::MountWebDav {
            sources,
            timeout_secs,
        } => exec_mount_webdav(sources, timeout_secs, policy, on_event, started),
        AgentCommand::Share {
            sources,
            timeout_secs,
            skip_build_caches,
            lan_only,
        } => exec_share(sources, timeout_secs, skip_build_caches, lan_only, policy, on_event, started),
        AgentCommand::Receive {
            code,
            dest,
            streams,
        } => exec_receive(code, dest, streams, policy, on_event, started),
        AgentCommand::LanPeers { timeout_secs } => exec_lan_peers(timeout_secs, started),
        AgentCommand::ClipboardPush {
            code,
            text,
            timeout_secs,
        } => exec_clipboard_push(code, text, timeout_secs, started),
        AgentCommand::Jobs { run_name } => exec_jobs(run_name, policy, on_event, started),
        AgentCommand::Diagnostics => exec_diagnostics(started),
        AgentCommand::Schema => exec_schema(started),
        AgentCommand::McpConfig { root_jail } => exec_mcp_config(root_jail.as_deref(), started),
    }
}

fn validate_all_paths(paths: &[String], policy: &AgentSafetyPolicy) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        out.push(policy.validate_path(Path::new(raw))?);
    }
    Ok(out)
}

fn parse_transfer_mode(mode: &str) -> TransferMode {
    match mode.to_ascii_lowercase().as_str() {
        "overwrite" | "all" => TransferMode::CopyOverwrite,
        "sync" | "mirror" => TransferMode::SyncSizeDate,
        "move" => TransferMode::MoveOverwrite,
        "move-no-overwrite" => TransferMode::MoveNoOverwrite,
        "delete" => TransferMode::DeleteAll,
        _ => TransferMode::DiffSizeDate,
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_copy_like(
    cmd_name: &str,
    sources: Vec<String>,
    dest: String,
    mode_str: &str,
    is_move: bool,
    verify: bool,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() || dest.is_empty() {
        return AgentOutcome::err(
            cmd_name,
            HeadlessExitCode::PreflightFailed,
            format!("{cmd_name} requires --sources and --dest"),
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err(cmd_name, HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dst = match policy.validate_path(Path::new(&dest)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err(cmd_name, HeadlessExitCode::PolicyBlocked, e, started),
    };

    let tmode = parse_transfer_mode(mode_str);
    let destructive = is_move
        || matches!(
            tmode,
            TransferMode::CopyOverwrite | TransferMode::SyncSizeDate | TransferMode::MoveOverwrite
        );

    let mut copy_opts = CopyOptions::default();
    copy_opts.transfer_mode = tmode;
    copy_opts.verify = verify;

    let src_strs: Vec<String> = srcs.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let dst_str = dst.to_string_lossy().into_owned();

    if policy.dry_run || destructive {
        let decision = if destructive {
            policy.check_destructive(cmd_name)
        } else {
            DestructiveDecision::DryRunPreview {
                requires_confirmation: false,
                reason: "Dry-run preview requested".to_string(),
            }
        };
        if let DestructiveDecision::DryRunPreview {
            requires_confirmation,
            reason,
        } = decision
        {
            let preview = compute_diff_preview_for_sources(&src_strs, &dst_str, &copy_opts);
            let preview_json = parse_json(&preview.to_json()).unwrap_or(JsonVal::Null);
            let data = JsonVal::obj(vec![
                ("requires_confirmation", JsonVal::Bool(requires_confirmation)),
                ("reason", JsonVal::str_val(&reason)),
                ("mode", JsonVal::str_val(mode_str)),
                ("preview", preview_json),
            ]);
            return AgentOutcome::ok(
                cmd_name,
                true,
                data,
                format!(
                    "[DRY-RUN {cmd_name}] {reason} (create={}, update={}, skip={}, delete={})",
                    preview.to_create,
                    preview.to_update,
                    preview.to_skip,
                    preview.to_delete
                ),
                started,
            );
        }
    }

    let undo_path = policy.resolve_undo_log_path(cmd_name);
    if let Some(ref up) = undo_path {
        copy_opts.undo_log_path = Some(up.to_string_lossy().into_owned());
    }

    let kind = if is_move { JobKind::Move } else { JobKind::Copy };
    let (final_state, final_progress) = if !is_move && mode_str.eq_ignore_ascii_case("stream") {
        let mut engine = CopyEngine::new();
        let Some(mut producer) = engine.start_streaming(&copy_opts, 32 * 1024 * 1024) else {
            return AgentOutcome::err(cmd_name, HeadlessExitCode::PreflightFailed,
                "Streaming is unavailable for this operation", started);
        };
        let mut roots = std::collections::HashSet::new();
        let mut failure = None;
        for src in &src_strs {
            let Some(name) = Path::new(src).file_name() else {
                failure = Some(format!("Missing source name: {src}")); break;
            };
            let target = dst.join(name).to_string_lossy().into_owned();
            if !roots.insert(target.to_uppercase()) {
                failure = Some(format!("Duplicate target: {target}")); break;
            }
            if let Err(reason) = producer.scan(src, &target) {
                failure = Some(reason); break;
            }
            on_event(&format_progress_event(&producer.progress()));
        }
        if let Some(reason) = failure {
            producer.fail(&reason);
            engine.wait();
            return AgentOutcome::err(cmd_name, HeadlessExitCode::PreflightFailed,
                format!("{reason}. {} completed entries retained", engine.progress().completed_files), started);
        }
        producer.finish();
        engine.wait();
        let progress = engine.progress();
        on_event(&format_progress_event(&progress));
        (engine.state(), progress)
    } else {
        let items = build_job_items(&src_strs, &dst_str, kind);
        if items.is_empty() {
            return AgentOutcome::err(cmd_name, HeadlessExitCode::PreflightFailed,
                "No files matched in --sources", started);
        }
        run_copy_engine_blocking(&items, &copy_opts, on_event)
    };
    let code = HeadlessExitCode::from_engine_state(final_state, final_progress.failed_files);
    let data = JsonVal::obj(vec![
        ("state", JsonVal::str_val(format!("{final_state:?}"))),
        ("completed_files", JsonVal::UInt(final_progress.completed_files)),
        ("total_files", JsonVal::UInt(final_progress.total_files)),
        ("failed_files", JsonVal::UInt(final_progress.failed_files)),
        ("skipped_files", JsonVal::UInt(final_progress.skipped_files)),
        ("completed_bytes", JsonVal::UInt(final_progress.completed_bytes)),
        ("total_bytes", JsonVal::UInt(final_progress.total_bytes)),
        (
            "undo_log",
            undo_path
                .map(|p| JsonVal::str_val(p.to_string_lossy().into_owned()))
                .unwrap_or(JsonVal::Null),
        ),
    ]);
    let summary = format!(
        "{cmd_name}: {:?} — {}/{} files ({} bytes, failed={}, skipped={})",
        final_state,
        final_progress.completed_files,
        final_progress.total_files,
        final_progress.completed_bytes,
        final_progress.failed_files,
        final_progress.skipped_files
    );
    AgentOutcome {
        command: cmd_name.to_string(),
        ok: code == HeadlessExitCode::Success,
        exit_code: code,
        dry_run: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        data,
        error: if code == HeadlessExitCode::Success {
            None
        } else {
            Some(summary.clone())
        },
        human_summary: summary,
    }
}

fn exec_delete(
    sources: Vec<String>,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() {
        return AgentOutcome::err(
            "delete",
            HeadlessExitCode::PreflightFailed,
            "delete requires --sources",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("delete", HeadlessExitCode::PolicyBlocked, e, started),
    };

    if let DestructiveDecision::DryRunPreview {
        requires_confirmation,
        reason,
    } = policy.check_destructive("delete")
    {
        let targets: Vec<JsonVal> = srcs
            .iter()
            .map(|p| {
                let exists = p.exists();
                let is_dir = p.is_dir();
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                JsonVal::obj(vec![
                    ("path", JsonVal::str_val(p.to_string_lossy().into_owned())),
                    ("exists", JsonVal::Bool(exists)),
                    ("is_dir", JsonVal::Bool(is_dir)),
                    ("size", JsonVal::UInt(size)),
                ])
            })
            .collect();
        let count = targets.len();
        return AgentOutcome::ok(
            "delete",
            true,
            JsonVal::obj(vec![
                ("requires_confirmation", JsonVal::Bool(requires_confirmation)),
                ("reason", JsonVal::str_val(&reason)),
                ("targets", JsonVal::Array(targets)),
            ]),
            format!("[DRY-RUN delete] {reason} ({count} target(s))"),
            started,
        );
    }

    let mut items = Vec::new();
    let mut next_id = 1u64;
    for src in &srcs {
        let s = src.to_string_lossy().into_owned();
        if src.is_dir() {
            let _ = scan_directory(&s, &s, JobKind::Copy, &mut items, &mut next_id, None);
            items.push(JobItem {
                id: next_id,
                source: s.clone(),
                destination: s,
                size: 0,
                is_directory: true,
                kind: JobKind::Copy,
                ..JobItem::default()
            });
            next_id += 1;
        } else {
            let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            items.push(JobItem {
                id: next_id,
                source: s.clone(),
                destination: s,
                size,
                is_directory: false,
                kind: JobKind::Copy,
                ..JobItem::default()
            });
            next_id += 1;
        }
    }

    let mut copy_opts = CopyOptions::default();
    copy_opts.transfer_mode = TransferMode::DeleteAll;
    let (final_state, final_progress) = run_copy_engine_blocking(&items, &copy_opts, on_event);
    let code = HeadlessExitCode::from_engine_state(final_state, final_progress.failed_files);
    let summary = format!(
        "delete: {:?} — {} deleted, {} failed",
        final_state, final_progress.completed_files, final_progress.failed_files
    );
    AgentOutcome {
        command: "delete".to_string(),
        ok: code == HeadlessExitCode::Success,
        exit_code: code,
        dry_run: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        data: JsonVal::obj(vec![
            ("state", JsonVal::str_val(format!("{final_state:?}"))),
            ("completed_files", JsonVal::UInt(final_progress.completed_files)),
            ("failed_files", JsonVal::UInt(final_progress.failed_files)),
        ]),
        error: if code == HeadlessExitCode::Success {
            None
        } else {
            Some(summary.clone())
        },
        human_summary: summary,
    }
}

fn exec_diff(
    sources: Vec<String>,
    dest: String,
    mode: &str,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() || dest.is_empty() {
        return AgentOutcome::err(
            "diff",
            HeadlessExitCode::PreflightFailed,
            "diff requires --sources and --dest",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("diff", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dst = match policy.validate_path(Path::new(&dest)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("diff", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let mut copy_opts = CopyOptions::default();
    copy_opts.transfer_mode = parse_transfer_mode(mode);
    let src_strs: Vec<String> = srcs.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let preview = compute_diff_preview_for_sources(&src_strs, &dst.to_string_lossy(), &copy_opts);
    let parsed = parse_json(&preview.to_json()).unwrap_or(JsonVal::Null);
    AgentOutcome::ok(
        "diff",
        true,
        parsed,
        preview.format_text(100),
        started,
    )
}

fn exec_preflight(
    sources: Vec<String>,
    dest: String,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() || dest.is_empty() {
        return AgentOutcome::err(
            "preflight",
            HeadlessExitCode::PreflightFailed,
            "preflight requires --sources and --dest",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("preflight", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dst = match policy.validate_path(Path::new(&dest)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("preflight", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let report = run_preflight_check(&srcs, &dst);
    let has_blockers = report.has_blockers();
    let code = if has_blockers {
        HeadlessExitCode::PreflightFailed
    } else {
        HeadlessExitCode::Success
    };
    let summary = report.format_summary();
    let data = JsonVal::obj(vec![
        ("has_blockers", JsonVal::Bool(has_blockers)),
        ("summary", JsonVal::str_val(&summary)),
    ]);
    AgentOutcome {
        command: "preflight".to_string(),
        ok: !has_blockers,
        exit_code: code,
        dry_run: true,
        elapsed_ms: started.elapsed().as_millis() as u64,
        data,
        error: if has_blockers { Some(summary.clone()) } else { None },
        human_summary: summary,
    }
}

fn exec_verify(
    path: String,
    create_p: Option<String>,
    scrub_p: Option<String>,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if path.is_empty() {
        return AgentOutcome::err(
            "verify",
            HeadlessExitCode::PreflightFailed,
            "verify requires --path",
            started,
        );
    }
    let root = match policy.validate_path(Path::new(&path)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("verify", HeadlessExitCode::PolicyBlocked, e, started),
    };
    if let Some(mpath) = create_p {
        let mpath_ok = match policy.validate_path(Path::new(&mpath)) {
            Ok(v) => v,
            Err(e) => return AgentOutcome::err("verify", HeadlessExitCode::PolicyBlocked, e, started),
        };
        return match create_manifest(
            &root.to_string_lossy(),
            &mpath_ok,
            HashAlgo::Sha256,
            None,
            |_, _, _| {},
        ) {
            Ok(n) => AgentOutcome::ok(
                "verify",
                false,
                JsonVal::obj(vec![
                    ("action", JsonVal::str_val("create")),
                    ("manifest", JsonVal::str_val(mpath_ok.to_string_lossy().into_owned())),
                    ("files_hashed", JsonVal::UInt(n as u64)),
                ]),
                format!("Manifest created: {n} file(s) -> {}", mpath_ok.display()),
                started,
            ),
            Err(e) => AgentOutcome::err("verify", HeadlessExitCode::RuntimeError, e, started),
        };
    }
    if let Some(mpath) = scrub_p {
        let mpath_ok = match policy.validate_path(Path::new(&mpath)) {
            Ok(v) => v,
            Err(e) => return AgentOutcome::err("verify", HeadlessExitCode::PolicyBlocked, e, started),
        };
        return match scrub_manifest(&root.to_string_lossy(), &mpath_ok, None, |_, _, _| {}) {
            Ok(rep) => {
                let clean = rep.corrupted.is_empty() && rep.missing.is_empty();
                let code = if clean {
                    HeadlessExitCode::Success
                } else {
                    HeadlessExitCode::VerificationMismatch
                };
                let summary = format!(
                    "manifest scrub: ok={} corrupted={} missing={}",
                    rep.verified_ok,
                    rep.corrupted.len(),
                    rep.missing.len()
                );
                AgentOutcome {
                    command: "verify".to_string(),
                    ok: clean,
                    exit_code: code,
                    dry_run: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    data: JsonVal::obj(vec![
                        ("action", JsonVal::str_val("scrub")),
                        ("verified_ok", JsonVal::UInt(rep.verified_ok as u64)),
                        (
                            "corrupted",
                            JsonVal::Array(
                                rep.corrupted
                                    .into_iter()
                                    .map(|c| {
                                        JsonVal::obj(vec![
                                            ("path", JsonVal::str_val(c.relative_path)),
                                            ("expected_hash", JsonVal::str_val(c.expected_hash)),
                                            ("actual_hash", JsonVal::str_val(c.actual_hash)),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ),
                        (
                            "missing",
                            JsonVal::Array(rep.missing.into_iter().map(JsonVal::Str).collect()),
                        ),
                    ]),
                    error: if clean { None } else { Some(summary.clone()) },
                    human_summary: summary,
                }
            }
            Err(e) => AgentOutcome::err("verify", HeadlessExitCode::RuntimeError, e, started),
        };
    }
    AgentOutcome::err(
        "verify",
        HeadlessExitCode::PreflightFailed,
        "verify requires either --create <manifest> or --scrub <manifest>",
        started,
    )
}

fn exec_dedupe(sources: Vec<String>, policy: &AgentSafetyPolicy, started: Instant) -> AgentOutcome {
    if sources.is_empty() {
        return AgentOutcome::err(
            "dedupe",
            HeadlessExitCode::PreflightFailed,
            "dedupe requires --sources",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("dedupe", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dry = !matches!(policy.check_destructive("dedupe"), DestructiveDecision::Execute);
    let rep = dedupe_directories(
        &srcs,
        &DedupeOptions {
            dry_run: dry,
            ..DedupeOptions::default()
        },
    );
    let ok = rep.errors.is_empty();
    let summary = format!(
        "dedupe (dry_run={dry}): scanned={} groups={} linked={} bytes_reclaimed={} errors={}",
        rep.scanned_files,
        rep.duplicate_groups.len(),
        rep.linked_files,
        rep.bytes_reclaimed,
        rep.errors.len()
    );
    AgentOutcome {
        command: "dedupe".to_string(),
        ok,
        exit_code: if ok {
            HeadlessExitCode::Success
        } else {
            HeadlessExitCode::RuntimeError
        },
        dry_run: dry,
        elapsed_ms: started.elapsed().as_millis() as u64,
        data: JsonVal::obj(vec![
            ("scanned_files", JsonVal::UInt(rep.scanned_files)),
            ("duplicate_groups", JsonVal::UInt(rep.duplicate_groups.len() as u64)),
            ("linked_files", JsonVal::UInt(rep.linked_files)),
            ("bytes_reclaimed", JsonVal::UInt(rep.bytes_reclaimed)),
            ("requires_confirmation", JsonVal::Bool(dry && !policy.dry_run)),
            (
                "errors",
                JsonVal::Array(rep.errors.into_iter().map(JsonVal::Str).collect()),
            ),
        ]),
        error: if ok { None } else { Some(summary.clone()) },
        human_summary: summary,
    }
}

fn exec_fastcdc(
    old_file: String,
    new_file: String,
    out_file: Option<String>,
    avg_bits: u32,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if old_file.is_empty() || new_file.is_empty() {
        return AgentOutcome::err(
            "fastcdc",
            HeadlessExitCode::PreflightFailed,
            "fastcdc requires --old and --new",
            started,
        );
    }
    let old_p = match policy.validate_path(Path::new(&old_file)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("fastcdc", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let new_p = match policy.validate_path(Path::new(&new_file)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("fastcdc", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let cfg = FastCdcConfig::with_avg_bits(avg_bits);
    let plan = match plan_fastcdc_delta(&old_p, &new_p, &cfg) {
        Ok(p) => p,
        Err(e) => return AgentOutcome::err("fastcdc", HeadlessExitCode::RuntimeError, e, started),
    };

    let mut applied_bytes: Option<u64> = None;
    if let Some(out_raw) = out_file {
        let out_p = match policy.validate_path(Path::new(&out_raw)) {
            Ok(v) => v,
            Err(e) => return AgentOutcome::err("fastcdc", HeadlessExitCode::PolicyBlocked, e, started),
        };
        if !policy.dry_run {
            match apply_fastcdc_delta(&old_p, &new_p, &plan, &out_p) {
                Ok(n) => applied_bytes = Some(n),
                Err(e) => return AgentOutcome::err("fastcdc", HeadlessExitCode::RuntimeError, e, started),
            }
        }
    }

    let pct = plan.savings_ratio() * 100.0;
    let summary = format!(
        "fastcdc: total={} reused={} ({pct:.1}%) literal={} chunks_reused={} ops={}",
        plan.total_new_bytes,
        plan.reused_bytes,
        plan.literal_bytes,
        plan.reused_chunks,
        plan.ops.len()
    );
    AgentOutcome::ok(
        "fastcdc",
        applied_bytes.is_none(),
        JsonVal::obj(vec![
            ("total_new_bytes", JsonVal::UInt(plan.total_new_bytes)),
            ("reused_bytes", JsonVal::UInt(plan.reused_bytes)),
            ("literal_bytes", JsonVal::UInt(plan.literal_bytes)),
            ("reused_chunks", JsonVal::UInt(plan.reused_chunks)),
            ("literal_chunks", JsonVal::UInt(plan.literal_chunks)),
            ("savings_percent", JsonVal::Float((pct * 100.0).round() / 100.0)),
            (
                "applied_bytes",
                applied_bytes.map(JsonVal::UInt).unwrap_or(JsonVal::Null),
            ),
        ]),
        summary,
        started,
    )
}

fn exec_undo(log_path: String, policy: &AgentSafetyPolicy, started: Instant) -> AgentOutcome {
    if log_path.is_empty() {
        return AgentOutcome::err(
            "undo",
            HeadlessExitCode::PreflightFailed,
            "undo requires --log <path>",
            started,
        );
    }
    let p = match policy.validate_path(Path::new(&log_path)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("undo", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dry = !matches!(policy.check_destructive("undo"), DestructiveDecision::Execute);
    match rollback_transaction(&p, dry) {
        Ok(rep) => {
            let ok = rep.errors.is_empty();
            let summary = format!(
                "undo (dry_run={dry}): reverted={} skipped={} errors={}",
                rep.reverted,
                rep.skipped,
                rep.errors.len()
            );
            AgentOutcome {
                command: "undo".to_string(),
                ok,
                exit_code: if ok {
                    HeadlessExitCode::Success
                } else {
                    HeadlessExitCode::RuntimeError
                },
                dry_run: dry,
                elapsed_ms: started.elapsed().as_millis() as u64,
                data: JsonVal::obj(vec![
                    ("reverted", JsonVal::UInt(rep.reverted as u64)),
                    ("skipped", JsonVal::UInt(rep.skipped as u64)),
                    ("requires_confirmation", JsonVal::Bool(dry && !policy.dry_run)),
                    (
                        "errors",
                        JsonVal::Array(rep.errors.into_iter().map(JsonVal::Str).collect()),
                    ),
                ]),
                error: if ok { None } else { Some(summary.clone()) },
                human_summary: summary,
            }
        }
        Err(e) => AgentOutcome::err("undo", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_list(
    path: String,
    limit: usize,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    let target = if path.is_empty() { ".".to_string() } else { path };
    let p = match policy.validate_path(Path::new(&target)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("list", HeadlessExitCode::PolicyBlocked, e, started),
    };
    match list_local_dir(&p.to_string_lossy(), limit.clamp(1, 50_000)) {
        Ok((entries, truncated)) => {
            let count = entries.len();
            let arr: Vec<JsonVal> = entries
                .into_iter()
                .map(|e| {
                    JsonVal::obj(vec![
                        ("name", JsonVal::str_val(e.name)),
                        ("is_dir", JsonVal::Bool(e.is_dir)),
                        ("size", JsonVal::UInt(e.size)),
                        ("modified_unix", JsonVal::Int(e.modified_ts)),
                    ])
                })
                .collect();
            AgentOutcome::ok(
                "list",
                true,
                JsonVal::obj(vec![
                    ("path", JsonVal::str_val(p.to_string_lossy().into_owned())),
                    ("count", JsonVal::UInt(count as u64)),
                    ("truncated", JsonVal::Bool(truncated)),
                    ("entries", JsonVal::Array(arr)),
                ]),
                format!("list {}: {count} entries (truncated={truncated})", p.display()),
                started,
            )
        }
        Err(e) => AgentOutcome::err("list", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_stat(path: String, policy: &AgentSafetyPolicy, started: Instant) -> AgentOutcome {
    if path.is_empty() {
        return AgentOutcome::err(
            "stat",
            HeadlessExitCode::PreflightFailed,
            "stat requires --path",
            started,
        );
    }
    let p = match policy.validate_path(Path::new(&path)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("stat", HeadlessExitCode::PolicyBlocked, e, started),
    };
    match std::fs::metadata(&p) {
        Ok(meta) => {
            let mtime = meta.modified().map(system_time_to_unix).unwrap_or(0);
            AgentOutcome::ok(
                "stat",
                true,
                JsonVal::obj(vec![
                    ("path", JsonVal::str_val(p.to_string_lossy().into_owned())),
                    ("exists", JsonVal::Bool(true)),
                    ("is_dir", JsonVal::Bool(meta.is_dir())),
                    ("is_file", JsonVal::Bool(meta.is_file())),
                    ("size", JsonVal::UInt(meta.len())),
                    ("readonly", JsonVal::Bool(meta.permissions().readonly())),
                    ("modified_unix", JsonVal::Int(mtime)),
                ]),
                format!(
                    "stat {}: is_dir={} size={}",
                    p.display(),
                    meta.is_dir(),
                    meta.len()
                ),
                started,
            )
        }
        Err(e) => AgentOutcome::err("stat", HeadlessExitCode::RuntimeError, e.to_string(), started),
    }
}

fn exec_pack_sfx(
    sources: Vec<String>,
    out_exe: String,
    skip_build_caches: bool,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() || out_exe.is_empty() {
        return AgentOutcome::err(
            "pack-sfx",
            HeadlessExitCode::PreflightFailed,
            "pack-sfx requires --sources and --out",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-sfx", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let out_p = match policy.validate_path(Path::new(&out_exe)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-sfx", HeadlessExitCode::PolicyBlocked, e, started),
    };
    // Prefer sibling SuperCopy.exe GUI stub when invoked from supercopy-cli.exe so the output SFX
    // runs the Fluent Direct2D extractor window on double-click!
    let stub = resolve_sfx_stub_exe();
    match create_sfx_executable(&srcs, &out_p, stub.as_deref(), skip_build_caches, &mut |_| {}) {
        Ok(s) => AgentOutcome::ok(
            "pack-sfx",
            false,
            JsonVal::obj(vec![
                ("output", JsonVal::str_val(out_p.to_string_lossy().into_owned())),
                ("stub_bytes", JsonVal::UInt(s.stub_bytes)),
                ("files_packed", JsonVal::UInt(s.files_packed)),
                ("dirs_packed", JsonVal::UInt(s.dirs_packed)),
                ("uncompressed_bytes", JsonVal::UInt(s.uncompressed_bytes)),
                ("compressed_payload_bytes", JsonVal::UInt(s.compressed_payload_bytes)),
                ("total_output_bytes", JsonVal::UInt(s.total_output_bytes)),
            ]),
            format!(
                "pack-sfx: {} files -> {} ({} bytes)",
                s.files_packed,
                out_p.display(),
                s.total_output_bytes
            ),
            started,
        ),
        Err(e) => AgentOutcome::err("pack-sfx", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn resolve_sfx_stub_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join("SuperCopy.exe");
    if sibling.exists() {
        Some(sibling)
    } else {
        Some(exe)
    }
}

fn exec_extract_sfx(
    sfx_exe: String,
    dest: String,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if sfx_exe.is_empty() || dest.is_empty() {
        return AgentOutcome::err(
            "extract-sfx",
            HeadlessExitCode::PreflightFailed,
            "extract-sfx requires --sfx and --dest",
            started,
        );
    }
    let sfx_p = match policy.validate_path(Path::new(&sfx_exe)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("extract-sfx", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let dst_p = match policy.validate_path(Path::new(&dest)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("extract-sfx", HeadlessExitCode::PolicyBlocked, e, started),
    };
    match extract_sfx_executable(&sfx_p, &dst_p, None, &mut |_| {}) {
        Ok(s) => AgentOutcome::ok(
            "extract-sfx",
            false,
            JsonVal::obj(vec![
                ("dest", JsonVal::str_val(dst_p.to_string_lossy().into_owned())),
                ("files_extracted", JsonVal::UInt(s.files_extracted)),
                ("dirs_created", JsonVal::UInt(s.dirs_created)),
                ("bytes_extracted", JsonVal::UInt(s.bytes_extracted)),
            ]),
            format!(
                "extract-sfx: {} files ({} bytes) -> {}",
                s.files_extracted,
                s.bytes_extracted,
                dst_p.display()
            ),
            started,
        ),
        Err(e) => {
            let code = if e.contains("SHA-256") {
                HeadlessExitCode::VerificationMismatch
            } else {
                HeadlessExitCode::RuntimeError
            };
            AgentOutcome::err("extract-sfx", code, e, started)
        }
    }
}

fn exec_pack_iso(
    sources: Vec<String>,
    out_iso: String,
    label: String,
    skip_build_caches: bool,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() || out_iso.is_empty() {
        return AgentOutcome::err(
            "pack-iso",
            HeadlessExitCode::PreflightFailed,
            "pack-iso requires --sources and --out",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-iso", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let out_p = match policy.validate_path(Path::new(&out_iso)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-iso", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let opts = IsoOptions {
        volume_label: if label.is_empty() {
            "SUPERCOPY".to_string()
        } else {
            label
        },
        skip_build_caches,
    };
    match create_iso_image(&srcs, &out_p, &opts, &mut |_, _| {}) {
        Ok(s) => AgentOutcome::ok(
            "pack-iso",
            false,
            JsonVal::obj(vec![
                ("output", JsonVal::str_val(out_p.to_string_lossy().into_owned())),
                ("files_written", JsonVal::UInt(s.files_written)),
                ("directories_written", JsonVal::UInt(s.directories_written)),
                ("total_file_bytes", JsonVal::UInt(s.total_file_bytes)),
                ("iso_bytes", JsonVal::UInt(s.iso_bytes)),
                ("total_sectors", JsonVal::UInt(s.total_sectors as u64)),
            ]),
            format!(
                "pack-iso: {} files -> {} ({} bytes, {} sectors)",
                s.files_written,
                out_p.display(),
                s.iso_bytes,
                s.total_sectors
            ),
            started,
        ),
        Err(e) => AgentOutcome::err("pack-iso", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_inspect_iso(iso_path: String, policy: &AgentSafetyPolicy, started: Instant) -> AgentOutcome {
    if iso_path.is_empty() {
        return AgentOutcome::err(
            "inspect-iso",
            HeadlessExitCode::PreflightFailed,
            "inspect-iso requires --iso",
            started,
        );
    }
    let p = match policy.validate_path(Path::new(&iso_path)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("inspect-iso", HeadlessExitCode::PolicyBlocked, e, started),
    };
    match inspect_iso_image(&p) {
        Ok(rep) => {
            let count = rep.files.len();
            let files_json: Vec<JsonVal> = rep
                .files
                .into_iter()
                .map(|f| {
                    JsonVal::obj(vec![
                        ("path", JsonVal::str_val(f.path)),
                        ("size", JsonVal::UInt(f.size)),
                        ("extents", JsonVal::UInt(f.extents.len() as u64)),
                    ])
                })
                .collect();
            AgentOutcome::ok(
                "inspect-iso",
                true,
                JsonVal::obj(vec![
                    ("volume_label_iso", JsonVal::str_val(&rep.volume_label_iso)),
                    ("volume_label_joliet", JsonVal::str_val(&rep.volume_label_joliet)),
                    ("volume_sectors", JsonVal::UInt(rep.volume_sectors as u64)),
                    ("has_joliet_level3", JsonVal::Bool(rep.has_joliet_level3)),
                    ("file_count", JsonVal::UInt(count as u64)),
                    ("files", JsonVal::Array(files_json)),
                ]),
                format!(
                    "inspect-iso {}: label='{}' joliet_v3={} files={count}",
                    p.display(),
                    rep.volume_label_joliet,
                    rep.has_joliet_level3
                ),
                started,
            )
        }
        Err(e) => AgentOutcome::err("inspect-iso", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_pack_zip(
    source_dir: String,
    out_zip: String,
    store: bool,
    policy: &AgentSafetyPolicy,
    started: Instant,
) -> AgentOutcome {
    if source_dir.is_empty() || out_zip.is_empty() {
        return AgentOutcome::err(
            "pack-zip",
            HeadlessExitCode::PreflightFailed,
            "pack-zip requires --source and --out",
            started,
        );
    }
    let src_p = match policy.validate_path(Path::new(&source_dir)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-zip", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let out_p = match policy.validate_path(Path::new(&out_zip)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("pack-zip", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let comp = if store {
        ZipCompression::Stored
    } else {
        ZipCompression::Deflate
    };
    match compress_directory_to_zip(&src_p, &out_p, comp) {
        Ok(s) => AgentOutcome::ok(
            "pack-zip",
            false,
            JsonVal::obj(vec![
                ("output", JsonVal::str_val(out_p.to_string_lossy().into_owned())),
                ("files_archived", JsonVal::UInt(s.files_archived)),
                ("uncompressed_bytes", JsonVal::UInt(s.uncompressed_bytes)),
                ("compressed_bytes", JsonVal::UInt(s.compressed_bytes)),
            ]),
            format!(
                "pack-zip: {} files ({} -> {} bytes) -> {}",
                s.files_archived,
                s.uncompressed_bytes,
                s.compressed_bytes,
                out_p.display()
            ),
            started,
        ),
        Err(e) => AgentOutcome::err("pack-zip", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_mount_webdav(
    sources: Vec<String>,
    timeout_secs: u64,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() {
        return AgentOutcome::err(
            "mount-webdav",
            HeadlessExitCode::PreflightFailed,
            "mount-webdav requires --sources",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("mount-webdav", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let mut entries = Vec::new();
    for src in &srcs {
        collect_webdav_entries(src, "", &mut entries);
    }
    let file_count = entries.len();
    let mut server = match WebDavLoopbackServer::start(entries) {
        Ok(s) => s,
        Err(e) => return AgentOutcome::err("mount-webdav", HeadlessExitCode::RuntimeError, e, started),
    };
    let unc = server.mount_unc_path();
    let url = server.http_url();
    let port = server.port();
    let hold = timeout_secs.clamp(1, 3600);
    let ready_ev = JsonVal::obj(vec![
        ("event", JsonVal::str_val("webdav_ready")),
        ("port", JsonVal::UInt(port as u64)),
        ("unc_path", JsonVal::str_val(&unc)),
        ("http_url", JsonVal::str_val(&url)),
        ("files", JsonVal::UInt(file_count as u64)),
        ("timeout_secs", JsonVal::UInt(hold)),
    ])
    .to_json_string();
    on_event(&ready_ev);

    std::thread::sleep(Duration::from_secs(hold));
    server.stop();

    AgentOutcome::ok(
        "mount-webdav",
        false,
        JsonVal::obj(vec![
            ("port", JsonVal::UInt(port as u64)),
            ("unc_path", JsonVal::str_val(&unc)),
            ("http_url", JsonVal::str_val(&url)),
            ("files", JsonVal::UInt(file_count as u64)),
            ("served_secs", JsonVal::UInt(hold)),
        ]),
        format!("mount-webdav served {file_count} files at {unc} for {hold}s"),
        started,
    )
}

fn collect_webdav_entries(path: &Path, prefix: &str, out: &mut Vec<VirtualMountEntry>) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel = if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    };
    if path.is_file() {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        out.push(VirtualMountEntry {
            rel_path: rel,
            size,
            backing: VirtualFileBacking::LocalPath(path.to_path_buf()),
        });
    } else if path.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                collect_webdav_entries(&entry.path(), &rel, out);
            }
        }
    }
}

fn exec_share(
    sources: Vec<String>,
    timeout_secs: u64,
    skip_build_caches: bool,
    lan_only: bool,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    if sources.is_empty() {
        return AgentOutcome::err(
            "share",
            HeadlessExitCode::PreflightFailed,
            "share requires --sources",
            started,
        );
    }
    let srcs = match validate_all_paths(&sources, policy) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("share", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let transferred = Arc::new(Mutex::new(0u64));
    let transferred_bg = Arc::clone(&transferred);
    let err_slot = Arc::new(Mutex::new(None::<String>));
    let err_bg = Arc::clone(&err_slot);

    let cfg = LanTransferConfig::default();
    let cb = move |ev: ShareCodeEvent| match ev {
        ShareCodeEvent::SenderBatchDone { bytes } => {
            if let Ok(mut g) = transferred_bg.lock() {
                *g = bytes;
            }
            done_bg.store(true, Ordering::SeqCst);
        }
        ShareCodeEvent::SenderBatchFailed { detail } | ShareCodeEvent::Failed { detail, .. } => {
            if let Ok(mut g) = err_bg.lock() {
                *g = Some(detail);
            }
            done_bg.store(true, Ordering::SeqCst);
        }
        ShareCodeEvent::Stopped => {
            done_bg.store(true, Ordering::SeqCst);
        }
        _ => {}
    };

    let handle = if lan_only {
        // Never advertise loopback as a LAN endpoint: a peer that receives 127.0.0.1 can never
        // reach this machine. With no physical NIC, fall back to virtual adapters (a VM guest's
        // bridged/NAT NIC) and otherwise leave the list empty for the NAT layer to fill.
        let mut ips = crate::net_transfer::discovery::enumerate_ipv4_addresses_with_mode(false);
        if ips.is_empty() {
            ips = crate::net_transfer::discovery::enumerate_ipv4_addresses_with_mode(true);
        }
        ips.retain(|ip| !ip.is_loopback());
        let advertise = ips;
        start_persistent_share_sender_v3(
            PersistentSenderOptions {
                mode: ShareTransportMode::Tcp,
                advertise_ips: advertise,
                use_firewall_port_range: false,
                enable_nat: false,
                fixed_port: None,
            },
            srcs,
            cfg,
            cb,
        )
    } else {
        let settings = crate::platform::Settings::load().unwrap_or_else(|_| crate::platform::Settings::defaults());
        start_wan_persistent_share_sender_with_relay(
            ShareTransportMode::Tcp,
            None,
            srcs,
            cfg,
            settings.lan_share_code_port,
            cb,
        )
    };

    let handle = match handle {
        Ok(h) => h,
        Err(e) => return AgentOutcome::err("share", HeadlessExitCode::RuntimeError, e, started),
    };
    handle.set_skip_build_caches(skip_build_caches);

    let code = handle.share_code();
    let qr_url = handle.browser_download_url().unwrap_or_default();
    let ready_ev = JsonVal::obj(vec![
        ("event", JsonVal::str_val("share_ready")),
        ("share_code", JsonVal::str_val(&code)),
        ("browser_url", JsonVal::str_val(&qr_url)),
        ("port", JsonVal::UInt(handle.port as u64)),
        ("e2ee", JsonVal::Bool(handle.is_e2ee())),
    ])
    .to_json_string();
    on_event(&ready_ev);

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 3600));
    while !done.load(Ordering::Relaxed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let final_code = handle.share_code();
    handle.cancel();

    let err_msg = err_slot.lock().ok().and_then(|g| g.clone());
    let bytes = transferred.lock().map(|g| *g).unwrap_or(0);
    if let Some(detail) = err_msg {
        return AgentOutcome::err("share", HeadlessExitCode::RuntimeError, detail, started);
    }

    AgentOutcome::ok(
        "share",
        false,
        JsonVal::obj(vec![
            ("share_code", JsonVal::str_val(&final_code)),
            ("browser_url", JsonVal::str_val(&qr_url)),
            ("port", JsonVal::UInt(handle.port as u64)),
            ("e2ee", JsonVal::Bool(handle.is_e2ee())),
            ("bytes_sent", JsonVal::UInt(bytes)),
            ("completed", JsonVal::Bool(done.load(Ordering::Relaxed))),
        ]),
        format!("share ({final_code}): sent {bytes} bytes"),
        started,
    )
}

fn exec_receive(
    code: String,
    dest: String,
    streams: usize,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    if code.is_empty() || dest.is_empty() {
        return AgentOutcome::err(
            "receive",
            HeadlessExitCode::PreflightFailed,
            "receive requires --code and --dest",
            started,
        );
    }
    let dst_p = match policy.validate_path(Path::new(&dest)) {
        Ok(v) => v,
        Err(e) => return AgentOutcome::err("receive", HeadlessExitCode::PolicyBlocked, e, started),
    };
    let mut cfg = LanTransferConfig::default();
    cfg.parallel_streams = streams.clamp(1, 8) as u32;
    let cancel = Arc::new(AtomicBool::new(false));
    let events_buf: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_bg = Arc::clone(&events_buf);

    let res = receive_via_share_code_with_status(&code, &dst_p, None, cfg, cancel, 3, &move |ev| {
        if let ShareCodeEvent::FileDone { name, verified } = ev {
            let line = JsonVal::obj(vec![
                ("event", JsonVal::str_val("file_done")),
                ("name", JsonVal::str_val(name)),
                ("verified", JsonVal::Bool(verified)),
            ])
            .to_json_string();
            if let Ok(mut g) = ev_bg.lock() {
                g.push(line);
            }
        }
    });

    if let Ok(lines) = events_buf.lock() {
        for line in lines.iter() {
            on_event(line);
        }
    }

    match res {
        Ok(bytes) => AgentOutcome::ok(
            "receive",
            false,
            JsonVal::obj(vec![
                ("dest", JsonVal::str_val(dst_p.to_string_lossy().into_owned())),
                ("bytes_received", JsonVal::UInt(bytes)),
            ]),
            format!("receive: {bytes} bytes -> {}", dst_p.display()),
            started,
        ),
        Err(e) => AgentOutcome::err("receive", HeadlessExitCode::RuntimeError, e, started),
    }
}

fn exec_lan_peers(timeout_secs: u64, started: Instant) -> AgentOutcome {
    let sock = match create_discovery_udp_socket() {
        Ok(s) => s,
        Err(e) => return AgentOutcome::err("lan-peers", HeadlessExitCode::RuntimeError, e, started),
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 15));
    let mut peers: HashMap<String, (String, String, u16)> = HashMap::new();
    let mut buf = [0u8; 512];
    while Instant::now() < deadline {
        if let Ok((n, src)) = sock.recv_from(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]);
            if let Some(peer) = decode_discovery_beacon(&text, src, 0) {
                peers.insert(
                    peer.instance_id,
                    (peer.hostname, peer.ip.to_string(), peer.tcp_port),
                );
            }
        }
    }
    let list: Vec<JsonVal> = peers
        .into_iter()
        .map(|(id, (host, ip, port))| {
            JsonVal::obj(vec![
                ("instance_id", JsonVal::str_val(id)),
                ("hostname", JsonVal::str_val(host)),
                ("ip", JsonVal::str_val(ip)),
                ("tcp_port", JsonVal::UInt(port as u64)),
            ])
        })
        .collect();
    let count = list.len();
    AgentOutcome::ok(
        "lan-peers",
        true,
        JsonVal::obj(vec![
            ("count", JsonVal::UInt(count as u64)),
            ("peers", JsonVal::Array(list)),
        ]),
        format!("lan-peers: discovered {count} peer(s)"),
        started,
    )
}

fn exec_clipboard_push(
    code: String,
    text: String,
    timeout_secs: u64,
    started: Instant,
) -> AgentOutcome {
    if code.is_empty() || text.is_empty() {
        return AgentOutcome::err(
            "clipboard-push",
            HeadlessExitCode::PreflightFailed,
            "clipboard-push requires --code and --text",
            started,
        );
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tx.send(ClipboardPayload::Text(text.clone()));
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let sent = Arc::new(AtomicBool::new(false));
    let sent_bg = Arc::clone(&sent);
    let tmp_dir = std::env::temp_dir().join(format!("sc_clip_push_{}", std::process::id()));
    let tmp_bg = tmp_dir.clone();
    let code_bg = code.clone();

    let join = std::thread::spawn(move || {
        let _ = receive_via_share_code_persistent_with_clipboard(
            &code_bg,
            &tmp_bg,
            LanTransferConfig::default(),
            cancel_bg,
            Some(rx),
            move |ev| {
                if matches!(ev, ShareCodeEvent::ClipboardSent { .. }) {
                    sent_bg.store(true, Ordering::SeqCst);
                }
            },
        );
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 30));
    while !sent.load(Ordering::Relaxed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
    }
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join();
    let _ = std::fs::remove_dir_all(&tmp_dir);

    if sent.load(Ordering::Relaxed) {
        AgentOutcome::ok(
            "clipboard-push",
            false,
            JsonVal::obj(vec![
                ("sent", JsonVal::Bool(true)),
                ("bytes", JsonVal::UInt(text.len() as u64)),
            ]),
            format!("clipboard-push: sent {} bytes", text.len()),
            started,
        )
    } else {
        AgentOutcome::err(
            "clipboard-push",
            HeadlessExitCode::RuntimeError,
            "Timed out waiting to push clipboard payload to peer",
            started,
        )
    }
}

fn exec_jobs(
    run_name: Option<String>,
    policy: &AgentSafetyPolicy,
    on_event: &mut dyn FnMut(&str),
    started: Instant,
) -> AgentOutcome {
    let jobs = load_jobs();
    if let Some(target_name) = run_name {
        let Some(job) = jobs.iter().find(|j| j.name.eq_ignore_ascii_case(&target_name)) else {
            return AgentOutcome::err(
                "jobs",
                HeadlessExitCode::PreflightFailed,
                format!("Saved job not found: {target_name}"),
                started,
            );
        };
        let job_sources: Vec<String> = job
            .source
            .split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let is_mv = job.mode.to_ascii_lowercase().contains("move");
        return exec_copy_like(
            "jobs",
            job_sources,
            job.destination.clone(),
            &job.mode,
            is_mv,
            job.verify,
            policy,
            on_event,
            started,
        );
    }

    let arr: Vec<JsonVal> = jobs
        .iter()
        .map(|j| {
            let scount = j
                .source
                .split([';', '\n'])
                .filter(|s| !s.trim().is_empty())
                .count();
            JsonVal::obj(vec![
                ("name", JsonVal::str_val(&j.name)),
                ("destination", JsonVal::str_val(&j.destination)),
                ("mode", JsonVal::str_val(&j.mode)),
                ("source_count", JsonVal::UInt(scount as u64)),
            ])
        })
        .collect();
    let count = arr.len();
    AgentOutcome::ok(
        "jobs",
        true,
        JsonVal::obj(vec![
            ("count", JsonVal::UInt(count as u64)),
            ("jobs", JsonVal::Array(arr)),
        ]),
        format!("jobs: {count} saved job(s)"),
        started,
    )
}

fn exec_diagnostics(started: Instant) -> AgentOutcome {
    let ioring = probe_ioring_capabilities();
    let rio = probe_winsock_rio();
    let nics = enumerate_multipath_nics();
    let nic_list: Vec<JsonVal> = nics
        .iter()
        .map(|n| {
            JsonVal::obj(vec![
                ("name", JsonVal::str_val(&n.friendly_name)),
                ("description", JsonVal::str_val(&n.description)),
                ("ipv4", JsonVal::str_val(n.ipv4.to_string())),
                ("tether_or_cellular", JsonVal::Bool(n.is_cellular_or_usb_tether())),
            ])
        })
        .collect();
    let self_report = crate::platform::self_check::run();
    AgentOutcome::ok(
        "diagnostics",
        true,
        JsonVal::obj(vec![
            ("version", JsonVal::str_val(env!("CARGO_PKG_VERSION"))),
            ("arch", JsonVal::str_val(std::env::consts::ARCH)),
            ("ioring_available", JsonVal::Bool(ioring.available)),
            ("ioring_max_version", JsonVal::UInt(ioring.max_version as u64)),
            ("winsock_rio_available", JsonVal::Bool(rio.available)),
            ("physical_nics", JsonVal::Array(nic_list)),
            ("dual_nic_ready", JsonVal::Bool(nics.len() >= 2)),
            ("self_check", JsonVal::str_val(&self_report)),
        ]),
        format!(
            "SuperCopy v{} ({}) — IoRing={} (v{}), RIO={}, physical_nics={}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            ioring.available,
            ioring.max_version,
            rio.available,
            nics.len()
        ),
        started,
    )
}

fn exec_schema(started: Instant) -> AgentOutcome {
    let schema = build_capabilities_schema();
    AgentOutcome::ok(
        "schema",
        true,
        schema,
        "SuperCopy Agent CLI v1 schema (22 commands + MCP JSON-RPC 2.0 stdio server)",
        started,
    )
}

fn exec_mcp_config(root_jail: Option<&str>, started: Instant) -> AgentOutcome {
    let exe_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "SuperCopyCLI.exe".to_string());
    let mut args = vec![JsonVal::str_val("mcp")];
    if let Some(root) = root_jail {
        args.push(JsonVal::str_val("--root"));
        args.push(JsonVal::str_val(root));
    }
    let cfg = JsonVal::obj(vec![(
        "mcpServers",
        JsonVal::obj(vec![(
            "supercopy",
            JsonVal::obj(vec![
                ("command", JsonVal::str_val(exe_path)),
                ("args", JsonVal::Array(args)),
            ]),
        )]),
    )]);
    let text = cfg.to_json_string();
    AgentOutcome::ok("mcp-config", true, cfg, text, started)
}

/// Machine-readable command/capability schema for autonomous AI agent discovery.
pub fn build_capabilities_schema() -> JsonVal {
    let cmds = [
        ("copy", "Copy files/folders (safe diff default; overwrite requires --yes)", "core"),
        ("move", "Move files/folders (destructive; requires --yes or previews dry-run)", "core"),
        ("sync", "Synchronize folders (--mirror requires --yes or previews dry-run)", "core"),
        ("delete", "Delete files/folders (destructive; requires --yes or previews dry-run)", "core"),
        ("diff", "Read-only transfer diff preview without mutating disk", "core"),
        ("preflight", "Check disk space, permissions, and path validity", "core"),
        ("verify", "Create or scrub SHA-256 verification manifest (exit 2 on mismatch)", "core"),
        ("dedupe", "Find or hardlink-deduplicate duplicate files (--yes to apply)", "core"),
        ("fastcdc", "FastCDC Gear Hash content-defined delta plan & reconstruction", "core"),
        ("undo", "Roll back a recorded transaction log (--yes to apply)", "core"),
        ("list", "List local directory entries with sizes and timestamps", "core"),
        ("stat", "Inspect metadata of a single local path", "core"),
        ("pack-sfx", "Package sources into a Self-Hosting SCPYSFX! executable", "packaging"),
        ("extract-sfx", "Extract and SHA-256 verify a SCPYSFX! executable", "packaging"),
        ("pack-iso", "Package sources into a mountable ISO 9660 + Joliet Level 3 image", "packaging"),
        ("inspect-iso", "Inspect PVD/Joliet metadata and files inside an .iso image", "packaging"),
        ("pack-zip", "Compress a directory into a pure-Rust ZIP archive", "packaging"),
        ("mount-webdav", "Serve a read-only 127.0.0.1 WebDAV virtual drive with auto-timeout", "packaging"),
        ("share", "Host an encrypted v3 Share-Code P2P session with auto-timeout", "p2p"),
        ("receive", "Receive files from a COPY-... Share Code (parallel streams)", "p2p"),
        ("lan-peers", "Discover active SuperCopy LAN peers via UDP multicast", "p2p"),
        ("clipboard-push", "Push UTF-8 text into a connected v3 E2EE peer's clipboard", "p2p"),
        ("jobs", "List or run saved SuperCopy Job Manager tasks", "system"),
        ("diagnostics", "Report OS, IoRing, WinSock RIO, physical NICs, and firewall state", "system"),
        ("schema", "Print this machine-readable capability manifest", "system"),
        ("mcp", "Run zero-crate Model Context Protocol (JSON-RPC 2.0) stdio server", "system"),
        ("mcp-config", "Print ready-to-paste mcpServers JSON configuration", "system"),
    ];

    let list: Vec<JsonVal> = cmds
        .iter()
        .map(|(name, desc, group)| {
            JsonVal::obj(vec![
                ("name", JsonVal::str_val(*name)),
                ("group", JsonVal::str_val(*group)),
                ("description", JsonVal::str_val(*desc)),
            ])
        })
        .collect();

    JsonVal::obj(vec![
        ("name", JsonVal::str_val("supercopy-cli")),
        ("version", JsonVal::str_val(env!("CARGO_PKG_VERSION"))),
        (
            "exit_codes",
            JsonVal::obj(vec![
                ("0", JsonVal::str_val("Success or safe dry-run preview")),
                ("1", JsonVal::str_val("Runtime, I/O, network, or argument error")),
                ("2", JsonVal::str_val("Verification / SHA-256 mismatch")),
                ("3", JsonVal::str_val("Cancelled")),
                ("4", JsonVal::str_val("Preflight check failed")),
                ("5", JsonVal::str_val("PolicyBlocked (path escaped --root jail)")),
            ]),
        ),
        (
            "safety",
            JsonVal::obj(vec![
                ("root_jail_env", JsonVal::str_val("SUPERCOPY_AGENT_ROOT")),
                ("root_jail_flag", JsonVal::str_val("--root <dir>")),
                ("destructive_requires", JsonVal::str_val("--yes")),
                ("default_without_yes", JsonVal::str_val("dry_run preview")),
            ]),
        ),
        ("commands", JsonVal::Array(list)),
    ])
}

fn build_job_items(sources: &[String], destination: &str, kind: JobKind) -> Vec<JobItem> {
    let mut items = Vec::new();
    let mut next_id = 1u64;
    let dst_trim = destination.trim_end_matches(['\\', '/']);
    for src in sources {
        let p = Path::new(src);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = if name.is_empty() {
            dst_trim.to_string()
        } else {
            format!("{dst_trim}\\{name}")
        };
        if p.is_dir() {
            let _ = scan_directory(src, &target, kind, &mut items, &mut next_id, None);
        } else {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            items.push(JobItem {
                id: next_id,
                source: src.clone(),
                destination: target,
                size,
                is_directory: false,
                kind,
                ..JobItem::default()
            });
            next_id += 1;
        }
    }
    items
}

fn run_copy_engine_blocking(
    items: &[JobItem],
    copy_opts: &CopyOptions,
    on_event: &mut dyn FnMut(&str),
) -> (EngineState, CopyProgress) {
    let last_progress = Arc::new(Mutex::new(CopyProgress::default()));
    let last_cb = Arc::clone(&last_progress);
    let emitted = Arc::new(Mutex::new(Vec::<String>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut engine = CopyEngine::new();
    engine.set_progress_callback(Some(Arc::new(move |prog| {
        if let Ok(mut g) = emitted_cb.lock() {
            g.push(format_progress_event(&prog));
        }
        if let Ok(mut lp) = last_cb.lock() {
            *lp = prog.clone();
        }
    })));

    if !engine.start(items, copy_opts) {
        return (EngineState::Failed, CopyProgress::default());
    }
    loop {
        let st = engine.state();
        if let Ok(mut g) = emitted.lock() {
            for line in g.drain(..) {
                on_event(&line);
            }
        }
        if matches!(
            st,
            EngineState::Completed | EngineState::Cancelled | EngineState::Failed | EngineState::Idle
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if let Ok(mut g) = emitted.lock() {
        for line in g.drain(..) {
            on_event(&line);
        }
    }
    let final_state = engine.state();
    let final_progress = last_progress.lock().map(|g| g.clone()).unwrap_or_default();
    (final_state, final_progress)
}
