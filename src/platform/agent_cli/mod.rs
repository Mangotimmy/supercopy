//! SuperCopy Agent CLI & Zero-Crate MCP Entry Point (`src/platform/agent_cli/mod.rs`).
//!
//! Shared between:
//! - `supercopy-cli.exe` (`src/bin/supercopy_cli.rs` — console subsystem, synchronous shells & MCP)
//! - `SuperCopy.exe cli <subcommand> ...` (`src/main.rs`)

pub mod dispatch;
pub mod json_val;
pub mod mcp;
pub mod safety;

use std::io::{self, Write};
use std::path::PathBuf;

use crate::core::json_api::HeadlessExitCode;
use crate::platform::agent_cli::dispatch::{execute_command, AgentCommand};
use crate::platform::agent_cli::safety::AgentSafetyPolicy;

/// Output mode selected via `--format auto|json|ndjson|text` (or `--json` / `--ndjson` / `--text`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Auto,
    Json,
    Ndjson,
    Text,
}

impl OutputFormat {
    /// Resolves `Auto` using Win32 `GetConsoleMode`: interactive TTY → `Text`, piped/agent → `Json`.
    pub fn resolve(self) -> Self {
        match self {
            Self::Auto => {
                if stdout_is_tty() {
                    Self::Text
                } else {
                    Self::Json
                }
            }
            other => other,
        }
    }
}

/// Returns `true` when `STD_OUTPUT_HANDLE` is an interactive Windows console (not a pipe/file).
pub fn stdout_is_tty() -> bool {
    use windows::Win32::System::Console::{GetConsoleMode, GetStdHandle, CONSOLE_MODE, STD_OUTPUT_HANDLE};
    unsafe {
        let Ok(handle) = GetStdHandle(STD_OUTPUT_HANDLE) else {
            return false;
        };
        if handle.is_invalid() || handle.0.is_null() {
            return false;
        }
        let mut mode = CONSOLE_MODE(0);
        GetConsoleMode(handle, &mut mode).is_ok()
    }
}

/// Prints concise CLI usage help for `supercopy-cli.exe` / `SuperCopy.exe cli`.
pub fn format_agent_cli_help() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    format!(
        "SuperCopy Agent CLI v{ver} (Zero-Crate Native Windows CLI + MCP Server)\n\
         \n\
         USAGE:\n\
           SuperCopyCLI.exe [GLOBAL OPTIONS] <COMMAND> [COMMAND OPTIONS]\n\
           SuperCopy.exe cli [GLOBAL OPTIONS] <COMMAND> [COMMAND OPTIONS]\n\
         \n\
         GLOBAL OPTIONS:\n\
           --format auto|json|ndjson|text   Output mode (auto = JSON when piped, text in TTY)\n\
           --json / --ndjson / --text       Shorthand for --format\n\
           --root <dir>                     Confine all file paths inside <dir> (env: SUPERCOPY_AGENT_ROOT)\n\
           --yes                            Confirm destructive ops (delete/move/overwrite/mirror/dedupe/undo)\n\
           --dry-run                        Force non-destructive preview\n\
           --undo-log <path> / --no-undo    Override or disable automatic undo transaction log\n\
           --timeout <secs>                 Auto-close timeout for share/mount-webdav (default 180)\n\
           -h, --help / -V, --version       Show help or version\n\
         \n\
         CORE FILE OPS & INTEGRITY:\n\
           copy         --sources <p...> --dest <dir> [--mode diff|overwrite|sync|stream] [--verify]\n\
           move         --sources <p...> --dest <dir> [--no-overwrite] [--verify] [--yes]\n\
           sync         --sources <p...> --dest <dir> [--mirror] [--verify] [--yes]\n\
           delete       --sources <p...> [--yes]\n\
           diff         --sources <p...> --dest <dir> [--mode diff|overwrite|sync]\n\
           preflight    --sources <p...> --dest <dir>\n\
           verify       --path <dir> (--create <manifest> | --scrub <manifest>)\n\
           dedupe       --sources <dir...> [--yes]\n\
           fastcdc      --old <file> --new <file> [--out <file>] [--avg-bits 10..22]\n\
           undo         --log <path.scundo> [--yes]\n\
           list         [--path <dir>] [--limit N]\n\
           stat         --path <file|dir>\n\
         \n\
         PACKAGING & VIRTUAL MOUNT:\n\
           pack-sfx     --sources <p...> --out <pkg.exe> [--skip-build-caches]\n\
           extract      --archive <zip|7z|tar.zst> --dest <dir>\n\
        extract-sfx  --sfx <pkg.exe> --dest <dir>\n\
           pack-iso     --sources <p...> --out <disc.iso> [--label <name>] [--skip-build-caches]\n\
           inspect-iso  --iso <disc.iso>\n\
           pack-zip     --source <dir> --out <archive.zip> [--store]\n\
           mount-webdav --sources <p...> [--timeout <secs>]\n\
         \n\
         WAN / LAN SHARE-CODE P2P:\n\
           share          --sources <p...> [--timeout <secs>] [--skip-build-caches] [--lan-only]\n\
           receive        --code <COPY-...> --dest <dir> [--streams 1..8]\n\
           lan-peers      [--timeout <secs>]\n\
           clipboard-push --code <COPY-...> --text <str> [--timeout <secs>]\n\
         \n\
         SYSTEM, MCP & INTROSPECTION:\n\
           mcp          Run JSON-RPC 2.0 Model Context Protocol server over stdio\n\
           mcp-config   Print ready-to-paste mcpServers JSON for Antigravity / Claude Code / Cursor\n\
           schema       Print full machine-readable command & exit-code schema (JSON)\n\
           jobs         [--run <name>]  List or execute saved Job Manager tasks\n\
           diagnostics  Print OS, Win11 IoRing, WinSock RIO, physical NICs & firewall state\n\
         \n\
         EXIT CODES:\n\
           0 = Success / safe dry-run preview   1 = Runtime / I/O / argument error\n\
           2 = Verification / SHA-256 mismatch  3 = Cancelled\n\
           4 = Preflight failed                 5 = PolicyBlocked (--root jail violation)\n"
    )
}

/// Parses and executes `args` (without executable name) and writes formatted output to `stdout`,
/// returning the deterministic process exit code (`0..=5`).
pub fn run_cli_args(args: &[String]) -> u8 {
    let mut format = OutputFormat::Auto;
    let mut policy = AgentSafetyPolicy::default();
    let mut positional: Vec<String> = Vec::new();

    // Pre-scan global flags that may appear before OR after the subcommand.
    let mut i = 0usize;
    let mut remaining: Vec<String> = Vec::new();
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--json" => format = OutputFormat::Json,
            "--ndjson" => format = OutputFormat::Ndjson,
            "--text" => {
                let is_clip = remaining
                    .first()
                    .map(|s| s.eq_ignore_ascii_case("clipboard-push"))
                    .unwrap_or(false);
                if is_clip && i + 1 < args.len() {
                    remaining.push(args[i].clone());
                    i += 1;
                    remaining.push(args[i].clone());
                } else {
                    format = OutputFormat::Text;
                }
            }
            "--format" if i + 1 < args.len() => {
                i += 1;
                format = match args[i].to_ascii_lowercase().as_str() {
                    "json" => OutputFormat::Json,
                    "ndjson" => OutputFormat::Ndjson,
                    "text" => OutputFormat::Text,
                    _ => OutputFormat::Auto,
                };
            }
            arg if arg.starts_with("--format=") => {
                format = match arg[9..].to_ascii_lowercase().as_str() {
                    "json" => OutputFormat::Json,
                    "ndjson" => OutputFormat::Ndjson,
                    "text" => OutputFormat::Text,
                    _ => OutputFormat::Auto,
                };
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                policy.root_jail = Some(PathBuf::from(args[i].trim_matches('"')));
            }
            arg if arg.starts_with("--root=") => {
                policy.root_jail = Some(PathBuf::from(arg[7..].trim_matches('"')));
            }
            "--yes" | "-y" => policy.yes = true,
            "--dry-run" => policy.dry_run = true,
            "--no-undo" => policy.no_undo = true,
            "--undo-log" if i + 1 < args.len() => {
                i += 1;
                policy.undo_log_override = Some(PathBuf::from(args[i].trim_matches('"')));
            }
            "--timeout" if i + 1 < args.len() => {
                i += 1;
                if let Ok(secs) = args[i].parse::<u64>() {
                    policy.network_timeout_secs = secs;
                }
            }
            arg if arg.starts_with("--timeout=") => {
                if let Ok(secs) = arg[10..].parse::<u64>() {
                    policy.network_timeout_secs = secs;
                }
            }
            _ => {
                remaining.push(args[i].clone());
            }
        }
        i += 1;
    }

    if remaining.is_empty()
        || remaining[0].eq_ignore_ascii_case("--help")
        || remaining[0] == "-h"
        || remaining[0] == "/?"
        || remaining[0].eq_ignore_ascii_case("help")
    {
        print!("{}", format_agent_cli_help());
        return HeadlessExitCode::Success as u8;
    }
    if remaining[0].eq_ignore_ascii_case("--version") || remaining[0] == "-V" {
        let resolved = format.resolve();
        if resolved == OutputFormat::Text {
            println!("supercopy-cli v{}", env!("CARGO_PKG_VERSION"));
        } else {
            println!(
                "{{\"ok\":true,\"command\":\"version\",\"version\":\"{}\"}}",
                env!("CARGO_PKG_VERSION")
            );
        }
        return HeadlessExitCode::Success as u8;
    }

    let sub = remaining[0].to_ascii_lowercase();
    let sub_args = &remaining[1..];

    // Special mode: MCP JSON-RPC 2.0 stdio server.
    if sub == "mcp" {
        let stdin = io::stdin();
        let stdout = io::stdout();
        return match mcp::run_mcp_stdio(stdin.lock(), stdout.lock(), &policy) {
            Ok(()) => HeadlessExitCode::Success as u8,
            Err(e) => {
                eprintln!("supercopy-cli mcp error: {e}");
                HeadlessExitCode::RuntimeError as u8
            }
        };
    }

    let resolved_format = format.resolve();
    let cmd = match parse_subcommand(&sub, sub_args, &policy, &mut positional) {
        Ok(c) => c,
        Err(msg) => {
            if resolved_format == OutputFormat::Text {
                eprintln!("Error: {msg}");
            } else {
                println!(
                    "{{\"ok\":false,\"command\":\"{}\",\"exit_code\":1,\"error\":\"{}\"}}",
                    crate::core::journal::json_escape(&sub),
                    crate::core::journal::json_escape(&msg)
                );
            }
            return HeadlessExitCode::RuntimeError as u8;
        }
    };

    let outcome = execute_command(cmd, &policy, &mut |ndjson_line| {
        if resolved_format == OutputFormat::Ndjson {
            println!("{ndjson_line}");
            let _ = io::stdout().flush();
        }
    });

    match resolved_format {
        OutputFormat::Text => {
            println!("{}", outcome.human_summary);
        }
        OutputFormat::Json | OutputFormat::Ndjson | OutputFormat::Auto => {
            println!("{}", outcome.to_envelope_json().to_json_string());
        }
    }
    let _ = io::stdout().flush();
    outcome.exit_code as u8
}

fn parse_subcommand(
    sub: &str,
    args: &[String],
    policy: &AgentSafetyPolicy,
    _positional: &mut Vec<String>,
) -> Result<AgentCommand, String> {
    let mut sources: Vec<String> = Vec::new();
    let mut dest = String::new();
    let mut out = String::new();
    let mut path = String::new();
    let mut mode = "diff".to_string();
    let mut verify = false;
    let mut no_overwrite = false;
    let mut mirror = false;
    let mut create_manifest: Option<String> = None;
    let mut scrub_manifest: Option<String> = None;
    let mut old_file = String::new();
    let mut new_file = String::new();
    let mut avg_bits = 14u32;
    let mut log_path = String::new();
    let mut limit = 500usize;
    let mut skip_build_caches = false;
    let mut sfx_exe = String::new();
    let mut label = String::new();
    let mut iso_path = String::new();
    let mut store = false;
    let mut lan_only = false;
    let mut code = String::new();
    let mut streams = 4usize;
    let mut text = String::new();
    let mut run_name: Option<String> = None;
    let mut timeout_override: Option<u64> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--sources" | "-s" => {
                while i + 1 < args.len() && !args[i + 1].starts_with("--") {
                    i += 1;
                    sources.push(args[i].trim_matches('"').to_string());
                }
            }
            "--source" if i + 1 < args.len() => {
                i += 1;
                sources.push(args[i].trim_matches('"').to_string());
            }
            "--dest" | "-d" if i + 1 < args.len() => {
                i += 1;
                dest = args[i].trim_matches('"').to_string();
            }
            arg if arg.starts_with("--dest=") => {
                dest = arg[7..].trim_matches('"').to_string();
            }
            "--out" | "-o" if i + 1 < args.len() => {
                i += 1;
                out = args[i].trim_matches('"').to_string();
            }
            arg if arg.starts_with("--out=") => {
                out = arg[6..].trim_matches('"').to_string();
            }
            "--path" | "-p" if i + 1 < args.len() => {
                i += 1;
                path = args[i].trim_matches('"').to_string();
            }
            arg if arg.starts_with("--path=") => {
                path = arg[7..].trim_matches('"').to_string();
            }
            "--mode" if i + 1 < args.len() => {
                i += 1;
                mode = args[i].clone();
            }
            arg if arg.starts_with("--mode=") => {
                mode = arg[7..].to_string();
            }
            "--verify" => verify = true,
            "--no-overwrite" => no_overwrite = true,
            "--mirror" => mirror = true,
            "--create" if i + 1 < args.len() => {
                i += 1;
                create_manifest = Some(args[i].trim_matches('"').to_string());
            }
            "--scrub" if i + 1 < args.len() => {
                i += 1;
                scrub_manifest = Some(args[i].trim_matches('"').to_string());
            }
            "--old" if i + 1 < args.len() => {
                i += 1;
                old_file = args[i].trim_matches('"').to_string();
            }
            "--new" if i + 1 < args.len() => {
                i += 1;
                new_file = args[i].trim_matches('"').to_string();
            }
            "--avg-bits" if i + 1 < args.len() => {
                i += 1;
                avg_bits = args[i].parse().unwrap_or(14);
            }
            "--log" if i + 1 < args.len() => {
                i += 1;
                log_path = args[i].trim_matches('"').to_string();
            }
            "--limit" if i + 1 < args.len() => {
                i += 1;
                limit = args[i].parse().unwrap_or(500);
            }
            "--skip-build-caches" => skip_build_caches = true,
            "--sfx" | "--archive" if i + 1 < args.len() => {
                i += 1;
                sfx_exe = args[i].trim_matches('"').to_string();
            }
            "--label" | "--iso-label" if i + 1 < args.len() => {
                i += 1;
                label = args[i].trim_matches('"').to_string();
            }
            "--iso" if i + 1 < args.len() => {
                i += 1;
                iso_path = args[i].trim_matches('"').to_string();
            }
            "--store" => store = true,
            "--lan-only" => lan_only = true,
            "--code" if i + 1 < args.len() => {
                i += 1;
                code = args[i].trim().to_string();
            }
            "--streams" if i + 1 < args.len() => {
                i += 1;
                streams = args[i].parse().unwrap_or(4);
            }
            "--text" | "--content" if i + 1 < args.len() => {
                i += 1;
                text = args[i].clone();
            }
            "--run" if i + 1 < args.len() => {
                i += 1;
                run_name = Some(args[i].clone());
            }
            "--timeout" if i + 1 < args.len() => {
                i += 1;
                timeout_override = args[i].parse().ok();
            }
            other if !other.starts_with('-') => {
                if path.is_empty() && matches!(sub, "list" | "stat" | "verify") {
                    path = other.trim_matches('"').to_string();
                } else if iso_path.is_empty() && sub == "inspect-iso" {
                    iso_path = other.trim_matches('"').to_string();
                } else if sfx_exe.is_empty() && sub == "extract-sfx" {
                    sfx_exe = other.trim_matches('"').to_string();
                } else if log_path.is_empty() && sub == "undo" {
                    log_path = other.trim_matches('"').to_string();
                } else {
                    sources.push(other.trim_matches('"').to_string());
                }
            }
            other => {
                return Err(format!("Unknown option '{other}' for command '{sub}'"));
            }
        }
        i += 1;
    }

    match sub {
        "copy" => Ok(AgentCommand::Copy {
            sources,
            dest,
            mode,
            verify,
        }),
        "move" => Ok(AgentCommand::Move {
            sources,
            dest,
            no_overwrite,
            verify,
        }),
        "sync" => Ok(AgentCommand::Sync {
            sources,
            dest,
            mirror,
            verify,
        }),
        "delete" | "rm" => Ok(AgentCommand::Delete { sources }),
        "diff" => Ok(AgentCommand::Diff {
            sources,
            dest,
            mode,
        }),
        "preflight" => Ok(AgentCommand::Preflight { sources, dest }),
        "verify" => Ok(AgentCommand::Verify {
            path,
            create_manifest,
            scrub_manifest,
        }),
        "dedupe" => Ok(AgentCommand::Dedupe { sources }),
        "fastcdc" => Ok(AgentCommand::FastCdc {
            old_file,
            new_file,
            out_file: if out.is_empty() { None } else { Some(out) },
            avg_bits,
        }),
        "undo" => Ok(AgentCommand::Undo { log_path }),
        "list" | "ls" => Ok(AgentCommand::List { path, limit }),
        "stat" => Ok(AgentCommand::Stat { path }),
        "pack-sfx" => Ok(AgentCommand::PackSfx {
            sources,
            out_exe: out,
            skip_build_caches,
        }),
        "extract" => Ok(AgentCommand::ExtractArchive { archive: sfx_exe, dest }),
        "extract-sfx" => Ok(AgentCommand::ExtractSfx { sfx_exe, dest }),
        "pack-iso" => Ok(AgentCommand::PackIso {
            sources,
            out_iso: out,
            label,
            skip_build_caches,
        }),
        "inspect-iso" => Ok(AgentCommand::InspectIso { iso_path }),
        "pack-zip" => Ok(AgentCommand::PackZip {
            source_dir: sources.first().cloned().unwrap_or(path),
            out_zip: out,
            store,
        }),
        "mount-webdav" => Ok(AgentCommand::MountWebDav {
            sources,
            timeout_secs: timeout_override.unwrap_or(policy.network_timeout_secs),
        }),
        "share" => Ok(AgentCommand::Share {
            sources,
            timeout_secs: timeout_override.unwrap_or(policy.network_timeout_secs),
            skip_build_caches,
            lan_only,
        }),
        "receive" => Ok(AgentCommand::Receive {
            code,
            dest,
            streams,
        }),
        "lan-peers" => Ok(AgentCommand::LanPeers {
            timeout_secs: timeout_override.unwrap_or(2),
        }),
        "clipboard-push" => Ok(AgentCommand::ClipboardPush {
            code,
            text,
            timeout_secs: timeout_override.unwrap_or(5),
        }),
        "jobs" => Ok(AgentCommand::Jobs { run_name }),
        "diagnostics" | "self-check" => Ok(AgentCommand::Diagnostics),
        "schema" | "capabilities" => Ok(AgentCommand::Schema),
        "mcp-config" => Ok(AgentCommand::McpConfig {
            root_jail: policy
                .root_jail
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        }),
        other => Err(format!(
            "Unknown command '{other}'. Run 'SuperCopyCLI.exe --help' or 'SuperCopyCLI.exe schema'."
        )),
    }
}
