//! Zero-Crate Model Context Protocol (MCP) JSON-RPC 2.0 Stdio Server (`src/platform/agent_cli/mcp.rs`).
//!
//! Exposes SuperCopy's entire engine directly as native AI agent tools over `stdin`/`stdout`
//! (supporting both newline-delimited JSON-RPC 2.0 and `Content-Length:` header framing) with
//! **zero external crates**. Every tool call executes through [`execute_command`] under the
//! server's [`AgentSafetyPolicy`] (`--root` / `SUPERCOPY_AGENT_ROOT` jail + `--yes` destructive guard).

use std::io::{BufRead, Write};

use crate::platform::agent_cli::dispatch::{execute_command, AgentCommand};
use crate::platform::agent_cli::json_val::{parse_json, JsonVal};
use crate::platform::agent_cli::safety::AgentSafetyPolicy;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Runs the MCP JSON-RPC 2.0 stdio loop until EOF on `reader`.
pub fn run_mcp_stdio<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    base_policy: &AgentSafetyPolicy,
) -> Result<(), String> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("MCP stdin read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Support optional LSP-style `Content-Length: N` framing in addition to newline-delimited JSON.
        let payload_str = if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len: usize = rest
                .trim()
                .parse()
                .map_err(|_| "Invalid Content-Length header".to_string())?;
            // Consume remaining header lines until blank line.
            loop {
                let mut hdr = String::new();
                let hn = reader
                    .read_line(&mut hdr)
                    .map_err(|e| format!("MCP header read error: {e}"))?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; content_len];
            reader
                .read_exact(&mut body)
                .map_err(|e| format!("MCP body read error: {e}"))?;
            String::from_utf8(body).map_err(|_| "Invalid UTF-8 in MCP body".to_string())?
        } else {
            trimmed.to_string()
        };

        if let Some(resp) = handle_mcp_request_line(&payload_str, base_policy) {
            let wire = resp.to_json_string();
            writeln!(writer, "{wire}").map_err(|e| format!("MCP stdout write error: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("MCP stdout flush error: {e}"))?;
        }
    }
    Ok(())
}

/// Processes a single JSON-RPC 2.0 request string and returns `Some(response)` for requests
/// (or `None` for notifications that must not emit a response).
pub fn handle_mcp_request_line(raw: &str, base_policy: &AgentSafetyPolicy) -> Option<JsonVal> {
    let req = match parse_json(raw) {
        Ok(v) => v,
        Err(err) => {
            return Some(jsonrpc_error(JsonVal::Null, -32700, &format!("Parse error: {err}")));
        }
    };

    let id = req.get("id").cloned();
    let method = req.get_str("method").unwrap_or("");

    // Notifications (no `id`) receive no JSON-RPC response per spec.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id_val = id.unwrap_or(JsonVal::Null);

    match method {
        "initialize" => Some(jsonrpc_result(
            id_val,
            JsonVal::obj(vec![
                ("protocolVersion", JsonVal::str_val(MCP_PROTOCOL_VERSION)),
                (
                    "capabilities",
                    JsonVal::obj(vec![("tools", JsonVal::obj(vec![]))]),
                ),
                (
                    "serverInfo",
                    JsonVal::obj(vec![
                        ("name", JsonVal::str_val("supercopy")),
                        ("version", JsonVal::str_val(env!("CARGO_PKG_VERSION"))),
                    ]),
                ),
            ]),
        )),
        "ping" => Some(jsonrpc_result(id_val, JsonVal::obj(vec![]))),
        "tools/list" => Some(jsonrpc_result(
            id_val,
            JsonVal::obj(vec![("tools", JsonVal::Array(build_mcp_tools_list()))]),
        )),
        "tools/call" => {
            let Some(params) = req.get("params") else {
                return Some(jsonrpc_error(id_val, -32602, "Missing params in tools/call"));
            };
            let tool_name = params.get_str("name").unwrap_or("");
            let empty_obj = JsonVal::obj(vec![]);
            let args = params.get("arguments").unwrap_or(&empty_obj);
            let mut call_policy = base_policy.clone();
            if let Some(yes) = args.get_bool("yes") {
                call_policy.yes = yes;
            }
            if let Some(dry) = args.get_bool("dry_run") {
                call_policy.dry_run = dry;
            }
            if let Some(t) = args.get_u64("timeout_secs") {
                call_policy.network_timeout_secs = t;
            }

            let cmd = match parse_mcp_tool_call(tool_name, args, &call_policy) {
                Ok(c) => c,
                Err(msg) => return Some(jsonrpc_error(id_val, -32602, &msg)),
            };
            let outcome = execute_command(cmd, &call_policy, &mut |_| {});
            let payload_text = outcome.to_envelope_json().to_json_string();
            Some(jsonrpc_result(
                id_val,
                JsonVal::obj(vec![
                    (
                        "content",
                        JsonVal::Array(vec![JsonVal::obj(vec![
                            ("type", JsonVal::str_val("text")),
                            ("text", JsonVal::str_val(payload_text)),
                        ])]),
                    ),
                    ("isError", JsonVal::Bool(!outcome.ok)),
                ]),
            ))
        }
        other => Some(jsonrpc_error(
            id_val,
            -32601,
            &format!("Method not found: {other}"),
        )),
    }
}

fn jsonrpc_result(id: JsonVal, result: JsonVal) -> JsonVal {
    JsonVal::obj(vec![
        ("jsonrpc", JsonVal::str_val("2.0")),
        ("id", id),
        ("result", result),
    ])
}

fn jsonrpc_error(id: JsonVal, code: i64, message: &str) -> JsonVal {
    JsonVal::obj(vec![
        ("jsonrpc", JsonVal::str_val("2.0")),
        ("id", id),
        (
            "error",
            JsonVal::obj(vec![
                ("code", JsonVal::Int(code)),
                ("message", JsonVal::str_val(message)),
            ]),
        ),
    ])
}

fn parse_mcp_tool_call(
    name: &str,
    args: &JsonVal,
    policy: &AgentSafetyPolicy,
) -> Result<AgentCommand, String> {
    let req_str = |k: &str| -> Result<String, String> {
        args.get_str(k)
            .map(str::to_string)
            .ok_or_else(|| format!("Tool '{name}' requires string argument '{k}'"))
    };
    let req_sources = || -> Result<Vec<String>, String> {
        let list = args.get_string_list("sources");
        if list.is_empty() {
            Err(format!("Tool '{name}' requires non-empty string array 'sources'"))
        } else {
            Ok(list)
        }
    };

    match name {
        "supercopy_copy" => Ok(AgentCommand::Copy {
            sources: req_sources()?,
            dest: req_str("dest")?,
            mode: args.get_str("mode").unwrap_or("diff").to_string(),
            verify: args.get_bool("verify").unwrap_or(false),
        }),
        "supercopy_move" => Ok(AgentCommand::Move {
            sources: req_sources()?,
            dest: req_str("dest")?,
            no_overwrite: args.get_bool("no_overwrite").unwrap_or(false),
            verify: args.get_bool("verify").unwrap_or(false),
        }),
        "supercopy_sync" => Ok(AgentCommand::Sync {
            sources: req_sources()?,
            dest: req_str("dest")?,
            mirror: args.get_bool("mirror").unwrap_or(false),
            verify: args.get_bool("verify").unwrap_or(false),
        }),
        "supercopy_delete" => Ok(AgentCommand::Delete {
            sources: req_sources()?,
        }),
        "supercopy_diff" => Ok(AgentCommand::Diff {
            sources: req_sources()?,
            dest: req_str("dest")?,
            mode: args.get_str("mode").unwrap_or("diff").to_string(),
        }),
        "supercopy_preflight" => Ok(AgentCommand::Preflight {
            sources: req_sources()?,
            dest: req_str("dest")?,
        }),
        "supercopy_verify" => Ok(AgentCommand::Verify {
            path: req_str("path")?,
            create_manifest: args.get_str("create_manifest").map(str::to_string),
            scrub_manifest: args.get_str("scrub_manifest").map(str::to_string),
        }),
        "supercopy_dedupe" => Ok(AgentCommand::Dedupe {
            sources: req_sources()?,
        }),
        "supercopy_fastcdc" => Ok(AgentCommand::FastCdc {
            old_file: req_str("old_file")?,
            new_file: req_str("new_file")?,
            out_file: args.get_str("out_file").map(str::to_string),
            avg_bits: args.get_u64("avg_bits").unwrap_or(14) as u32,
        }),
        "supercopy_undo" => Ok(AgentCommand::Undo {
            log_path: req_str("log_path")?,
        }),
        "supercopy_list" => Ok(AgentCommand::List {
            path: args.get_str("path").unwrap_or(".").to_string(),
            limit: args.get_u64("limit").unwrap_or(500) as usize,
        }),
        "supercopy_stat" => Ok(AgentCommand::Stat {
            path: req_str("path")?,
        }),
        "supercopy_pack_sfx" => Ok(AgentCommand::PackSfx {
            sources: req_sources()?,
            out_exe: req_str("out_exe")?,
            skip_build_caches: args.get_bool("skip_build_caches").unwrap_or(false),
        }),
        "supercopy_extract_sfx" => Ok(AgentCommand::ExtractSfx {
            sfx_exe: req_str("sfx_exe")?,
            dest: req_str("dest")?,
        }),
        "supercopy_pack_iso" => Ok(AgentCommand::PackIso {
            sources: req_sources()?,
            out_iso: req_str("out_iso")?,
            label: args.get_str("label").unwrap_or("SUPERCOPY").to_string(),
            skip_build_caches: args.get_bool("skip_build_caches").unwrap_or(false),
        }),
        "supercopy_inspect_iso" => Ok(AgentCommand::InspectIso {
            iso_path: req_str("iso_path")?,
        }),
        "supercopy_pack_zip" => Ok(AgentCommand::PackZip {
            source_dir: req_str("source_dir")?,
            out_zip: req_str("out_zip")?,
            store: args.get_bool("store").unwrap_or(false),
        }),
        "supercopy_mount_webdav" => Ok(AgentCommand::MountWebDav {
            sources: req_sources()?,
            timeout_secs: args.get_u64("timeout_secs").unwrap_or(policy.network_timeout_secs),
        }),
        "supercopy_share" => Ok(AgentCommand::Share {
            sources: req_sources()?,
            timeout_secs: args.get_u64("timeout_secs").unwrap_or(policy.network_timeout_secs),
            skip_build_caches: args.get_bool("skip_build_caches").unwrap_or(false),
            lan_only: args.get_bool("lan_only").unwrap_or(false),
        }),
        "supercopy_receive" => Ok(AgentCommand::Receive {
            code: req_str("code")?,
            dest: req_str("dest")?,
            streams: args.get_u64("streams").unwrap_or(4) as usize,
        }),
        "supercopy_lan_peers" => Ok(AgentCommand::LanPeers {
            timeout_secs: args.get_u64("timeout_secs").unwrap_or(2),
        }),
        "supercopy_clipboard_push" => Ok(AgentCommand::ClipboardPush {
            code: req_str("code")?,
            text: req_str("text")?,
            timeout_secs: args.get_u64("timeout_secs").unwrap_or(5),
        }),
        "supercopy_jobs" => Ok(AgentCommand::Jobs {
            run_name: args.get_str("run_name").map(str::to_string),
        }),
        "supercopy_diagnostics" => Ok(AgentCommand::Diagnostics),
        other => Err(format!("Unknown MCP tool: {other}")),
    }
}

fn prop(ty: &str, desc: &str) -> JsonVal {
    JsonVal::obj(vec![
        ("type", JsonVal::str_val(ty)),
        ("description", JsonVal::str_val(desc)),
    ])
}

fn str_array_prop(desc: &str) -> JsonVal {
    JsonVal::obj(vec![
        ("type", JsonVal::str_val("array")),
        ("items", JsonVal::obj(vec![("type", JsonVal::str_val("string"))])),
        ("description", JsonVal::str_val(desc)),
    ])
}

fn tool_def(name: &str, desc: &str, props: Vec<(&str, JsonVal)>, required: &[&str]) -> JsonVal {
    JsonVal::obj(vec![
        ("name", JsonVal::str_val(name)),
        ("description", JsonVal::str_val(desc)),
        (
            "inputSchema",
            JsonVal::obj(vec![
                ("type", JsonVal::str_val("object")),
                ("properties", JsonVal::obj(props)),
                (
                    "required",
                    JsonVal::Array(required.iter().map(|r| JsonVal::str_val(*r)).collect()),
                ),
            ]),
        ),
    ])
}

pub fn build_mcp_tools_list() -> Vec<JsonVal> {
    vec![
        tool_def(
            "supercopy_copy",
            "High-speed copy of files/folders with optional SHA-256 verification and automatic undo log. Overwrite mode requires yes=true or returns a dry-run preview.",
            vec![
                ("sources", str_array_prop("Source file or folder paths")),
                ("dest", prop("string", "Destination directory")),
                ("mode", prop("string", "diff (default) | overwrite | sync")),
                ("verify", prop("boolean", "Verify copied files with SHA-256")),
                ("yes", prop("boolean", "Confirm destructive overwrite/sync")),
                ("dry_run", prop("boolean", "Preview without writing to disk")),
            ],
            &["sources", "dest"],
        ),
        tool_def(
            "supercopy_move",
            "Move files/folders (destructive: previews dry-run unless yes=true).",
            vec![
                ("sources", str_array_prop("Source paths to move")),
                ("dest", prop("string", "Destination directory")),
                ("no_overwrite", prop("boolean", "Skip existing destination files")),
                ("verify", prop("boolean", "Verify with SHA-256 before deleting source")),
                ("yes", prop("boolean", "Confirm move execution")),
            ],
            &["sources", "dest"],
        ),
        tool_def(
            "supercopy_sync",
            "Synchronize source folder(s) into destination (mirror=true requires yes=true).",
            vec![
                ("sources", str_array_prop("Source folder paths")),
                ("dest", prop("string", "Destination folder")),
                ("mirror", prop("boolean", "Mirror mode (removes extra destination files)")),
                ("verify", prop("boolean", "Verify with SHA-256")),
                ("yes", prop("boolean", "Confirm mirror execution")),
            ],
            &["sources", "dest"],
        ),
        tool_def(
            "supercopy_delete",
            "Delete files/folders (destructive: returns dry-run preview unless yes=true).",
            vec![
                ("sources", str_array_prop("Paths to delete")),
                ("yes", prop("boolean", "Confirm deletion")),
            ],
            &["sources"],
        ),
        tool_def(
            "supercopy_diff",
            "Read-only preview of planned copy/overwrite/skip/delete actions.",
            vec![
                ("sources", str_array_prop("Source paths")),
                ("dest", prop("string", "Destination folder")),
                ("mode", prop("string", "diff | overwrite | sync")),
            ],
            &["sources", "dest"],
        ),
        tool_def(
            "supercopy_preflight",
            "Verify free disk space, permissions, and path validity before transferring.",
            vec![
                ("sources", str_array_prop("Source paths")),
                ("dest", prop("string", "Destination directory")),
            ],
            &["sources", "dest"],
        ),
        tool_def(
            "supercopy_verify",
            "Create or scrub a SHA-256 verification manifest for a directory.",
            vec![
                ("path", prop("string", "Directory to hash or verify")),
                ("create_manifest", prop("string", "Output manifest file path to create")),
                ("scrub_manifest", prop("string", "Existing manifest file path to verify against")),
            ],
            &["path"],
        ),
        tool_def(
            "supercopy_dedupe",
            "Scan for duplicate files and optionally reclaim space via NTFS hardlinks (dry-run unless yes=true).",
            vec![
                ("sources", str_array_prop("Directories to scan")),
                ("yes", prop("boolean", "Apply hardlink deduplication")),
            ],
            &["sources"],
        ),
        tool_def(
            "supercopy_fastcdc",
            "Compute FastCDC Gear Hash content-defined delta savings between old_file and new_file, optionally reconstructing out_file.",
            vec![
                ("old_file", prop("string", "Existing baseline file")),
                ("new_file", prop("string", "Updated target file")),
                ("out_file", prop("string", "Optional output path to reconstruct")),
                ("avg_bits", prop("integer", "Log2 average chunk size (10..22, default 14 = 16 KiB)")),
            ],
            &["old_file", "new_file"],
        ),
        tool_def(
            "supercopy_undo",
            "Roll back a recorded SuperCopy transaction undo log (dry-run unless yes=true).",
            vec![
                ("log_path", prop("string", "Path to .scundo transaction log")),
                ("yes", prop("boolean", "Execute rollback")),
            ],
            &["log_path"],
        ),
        tool_def(
            "supercopy_list",
            "List local directory contents with sizes and modification timestamps.",
            vec![
                ("path", prop("string", "Directory path (default '.')")),
                ("limit", prop("integer", "Maximum entries (default 500)")),
            ],
            &[],
        ),
        tool_def(
            "supercopy_stat",
            "Return metadata (size, type, readonly, mtime) for a local path.",
            vec![("path", prop("string", "File or directory path"))],
            &["path"],
        ),
        tool_def(
            "supercopy_pack_sfx",
            "Package files/folders into a Self-Hosting SCPYSFX! self-extracting executable.",
            vec![
                ("sources", str_array_prop("Source files or folders")),
                ("out_exe", prop("string", "Output .exe path")),
                ("skip_build_caches", prop("boolean", "Exclude node_modules/target/.vs/.git")),
            ],
            &["sources", "out_exe"],
        ),
        tool_def(
            "supercopy_extract_sfx",
            "Extract and SHA-256 verify a SCPYSFX! executable into dest.",
            vec![
                ("sfx_exe", prop("string", "Path to SCPYSFX! .exe")),
                ("dest", prop("string", "Destination extraction directory")),
            ],
            &["sfx_exe", "dest"],
        ),
        tool_def(
            "supercopy_pack_iso",
            "Package files/folders into a mountable ISO 9660 + Joliet Level 3 .iso image.",
            vec![
                ("sources", str_array_prop("Source files or folders")),
                ("out_iso", prop("string", "Output .iso path")),
                ("label", prop("string", "Volume label (default SUPERCOPY)")),
                ("skip_build_caches", prop("boolean", "Exclude build caches")),
            ],
            &["sources", "out_iso"],
        ),
        tool_def(
            "supercopy_inspect_iso",
            "Inspect ISO 9660 / Joliet Level 3 metadata and file listing inside an .iso image.",
            vec![("iso_path", prop("string", "Path to .iso image"))],
            &["iso_path"],
        ),
        tool_def(
            "supercopy_pack_zip",
            "Compress a directory into a pure-Rust ZIP archive.",
            vec![
                ("source_dir", prop("string", "Directory to compress")),
                ("out_zip", prop("string", "Output .zip path")),
                ("store", prop("boolean", "Store uncompressed (method 0)")),
            ],
            &["source_dir", "out_zip"],
        ),
        tool_def(
            "supercopy_mount_webdav",
            "Serve a read-only 127.0.0.1 WebDAV virtual drive for timeout_secs seconds.",
            vec![
                ("sources", str_array_prop("Source files or folders")),
                ("timeout_secs", prop("integer", "Auto-close duration in seconds")),
            ],
            &["sources"],
        ),
        tool_def(
            "supercopy_share",
            "Host an encrypted v3 E2EE Share-Code P2P session with bounded auto-close timeout.",
            vec![
                ("sources", str_array_prop("Source files or folders to share")),
                ("timeout_secs", prop("integer", "Auto-close timeout in seconds")),
                ("skip_build_caches", prop("boolean", "Exclude build caches")),
                ("lan_only", prop("boolean", "LAN/loopback only (skip WAN NAT/tunnel)")),
            ],
            &["sources"],
        ),
        tool_def(
            "supercopy_receive",
            "Receive files from a COPY-... Share Code into dest using parallel streams.",
            vec![
                ("code", prop("string", "COPY-... Share Code")),
                ("dest", prop("string", "Destination folder")),
                ("streams", prop("integer", "Parallel streams (1..8, default 4)")),
            ],
            &["code", "dest"],
        ),
        tool_def(
            "supercopy_lan_peers",
            "Discover active SuperCopy LAN peers via UDP multicast.",
            vec![("timeout_secs", prop("integer", "Scan duration in seconds (1..15)"))],
            &[],
        ),
        tool_def(
            "supercopy_clipboard_push",
            "Push UTF-8 text into a connected v3 E2EE peer's clipboard.",
            vec![
                ("code", prop("string", "Active v3 COPY-... Share Code")),
                ("text", prop("string", "UTF-8 text to push")),
                ("timeout_secs", prop("integer", "Timeout in seconds")),
            ],
            &["code", "text"],
        ),
        tool_def(
            "supercopy_jobs",
            "List saved SuperCopy jobs or execute a saved job by run_name.",
            vec![("run_name", prop("string", "Optional saved job name to execute"))],
            &[],
        ),
        tool_def(
            "supercopy_diagnostics",
            "Inspect SuperCopy version, CPU architecture, Win11 IoRing, WinSock RIO, physical NICs, and firewall state.",
            vec![],
            &[],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn mcp_stdio_handles_initialize_tools_list_and_guarded_tool_calls() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let jail = std::env::temp_dir().join(format!(
            "supercopy_mcp_test_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&jail).unwrap();
        let sample = jail.join("hello.txt");
        std::fs::write(&sample, b"MCP tool test payload").unwrap();

        let sample_esc = crate::core::journal::json_escape(&sample.to_string_lossy());
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"name\":\"supercopy_diagnostics\",\"arguments\":{{}}}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{{\"name\":\"supercopy_delete\",\"arguments\":{{\"sources\":[\"{sample_esc}\"]}}}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{{\"name\":\"supercopy_stat\",\"arguments\":{{\"path\":\"C:\\\\Windows\\\\win.ini\"}}}}}}\n"
        );

        let policy = AgentSafetyPolicy {
            root_jail: Some(jail.clone()),
            ..AgentSafetyPolicy::default()
        };
        let mut out = Vec::new();
        run_mcp_stdio(Cursor::new(input.as_bytes()), &mut out, &policy).expect("run mcp stdio");

        let output = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = output.lines().collect();
        // 5 responses (notifications/initialized produces none).
        assert_eq!(lines.len(), 5, "unexpected lines: {lines:?}");

        let r1 = parse_json(lines[0]).unwrap();
        assert_eq!(
            r1.get("result").and_then(|r| r.get_str("protocolVersion")),
            Some(MCP_PROTOCOL_VERSION)
        );

        let r2 = parse_json(lines[1]).unwrap();
        let tools = r2
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonVal::as_array)
            .expect("tools array");
        assert!(tools.len() >= 22);

        let r3 = parse_json(lines[2]).unwrap();
        assert_eq!(
            r3.get("result").and_then(|r| r.get_bool("isError")),
            Some(false)
        );

        // Delete without yes=true must be a dry-run preview and NOT delete hello.txt!
        let r4 = parse_json(lines[3]).unwrap();
        assert!(sample.exists(), "delete without yes=true must not remove file");
        let r4_text = r4
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get_str("text"))
            .unwrap();
        let r4_env = parse_json(r4_text).unwrap();
        assert_eq!(r4_env.get_bool("dry_run"), Some(true));

        // Path outside jail must fail with exit_code 5 (PolicyBlocked).
        let r5 = parse_json(lines[4]).unwrap();
        assert_eq!(
            r5.get("result").and_then(|r| r.get_bool("isError")),
            Some(true)
        );
        let r5_text = r5
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get_str("text"))
            .unwrap();
        let r5_env = parse_json(r5_text).unwrap();
        assert_eq!(r5_env.get_u64("exit_code"), Some(5));

        let _ = std::fs::remove_dir_all(&jail);
    }
}
