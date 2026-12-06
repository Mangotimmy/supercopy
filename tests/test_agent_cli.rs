//! End-to-end integration tests for the console-subsystem `supercopy-cli.exe` binary and
//! zero-crate MCP JSON-RPC 2.0 stdio server.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use supercopy::platform::agent_cli::json_val::{parse_json, JsonVal};

fn cli_exe() -> &'static str {
    env!("CARGO_BIN_EXE_supercopy-cli")
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "supercopy_agent_cli_{label}_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_cli(args: &[&str]) -> (i32, JsonVal, String) {
    let out = Command::new(cli_exe())
        .args(args)
        .output()
        .expect("spawn supercopy-cli");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let json = parse_json(&stdout).unwrap_or_else(|e| {
        panic!(
            "Expected auto-JSON on piped stdout for {args:?}, got parse error {e}; stdout={stdout:?}; stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, json, stdout)
}

#[test]
fn cli_schema_mcp_config_and_diagnostics_auto_emit_json_when_piped() {
    let (c1, j1, _) = run_cli(&["schema"]);
    assert_eq!(c1, 0);
    assert_eq!(j1.get_bool("ok"), Some(true));
    let cmds = j1
        .get("data")
        .and_then(|d| d.get("commands"))
        .and_then(JsonVal::as_array)
        .expect("commands list");
    assert!(cmds.len() >= 22);

    let (c2, j2, _) = run_cli(&["mcp-config", "--root", "C:\\Work"]);
    assert_eq!(c2, 0);
    assert!(j2
        .get("data")
        .and_then(|d| d.get("mcpServers"))
        .and_then(|m| m.get("supercopy"))
        .is_some());

    let (c3, j3, _) = run_cli(&["diagnostics"]);
    assert_eq!(c3, 0);
    assert_eq!(j3.get_bool("ok"), Some(true));
    assert!(j3.get("data").and_then(|d| d.get_str("version")).is_some());
}

#[test]
fn cli_copy_diff_verify_delete_guard_and_root_jail_work_end_to_end() {
    let root = temp_dir("core_ops");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let file_a = src.join("alpha.txt");
    std::fs::write(&file_a, b"SuperCopy Agent CLI payload 12345").unwrap();

    let root_s = root.to_string_lossy().into_owned();
    let src_s = src.to_string_lossy().into_owned();
    let dst_s = dst.to_string_lossy().into_owned();

    // 1. Copy inside --root jail
    let (code, j, _) = run_cli(&[
        "--root",
        &root_s,
        "--no-undo",
        "copy",
        "--sources",
        &src_s,
        "--dest",
        &dst_s,
        "--verify",
    ]);
    assert_eq!(code, 0);
    assert_eq!(j.get_bool("ok"), Some(true));
    let copied = dst.join("src\\alpha.txt");
    assert_eq!(std::fs::read(&copied).unwrap(), b"SuperCopy Agent CLI payload 12345");

    // 2. PolicyBlocked (exit code 5) when escaping --root jail
    let (code_jail, j_jail, _) = run_cli(&[
        "--root",
        &root_s,
        "stat",
        "--path",
        "C:\\Windows\\win.ini",
    ]);
    assert_eq!(code_jail, 5);
    assert_eq!(j_jail.get_bool("ok"), Some(false));
    assert_eq!(j_jail.get_u64("exit_code"), Some(5));

    // 3. Verify manifest create + scrub + mismatch exit code 2
    let manifest = root.join("check.sha256");
    let manifest_s = manifest.to_string_lossy().into_owned();
    let (cm, _, _) = run_cli(&[
        "--root",
        &root_s,
        "verify",
        "--path",
        &dst_s,
        "--create",
        &manifest_s,
    ]);
    assert_eq!(cm, 0);

    let (cs_ok, _, _) = run_cli(&[
        "--root",
        &root_s,
        "verify",
        "--path",
        &dst_s,
        "--scrub",
        &manifest_s,
    ]);
    assert_eq!(cs_ok, 0);

    std::fs::write(&copied, b"TAMPERED BYTES!").unwrap();
    let (cs_bad, j_bad, _) = run_cli(&[
        "--root",
        &root_s,
        "verify",
        "--path",
        &dst_s,
        "--scrub",
        &manifest_s,
    ]);
    assert_eq!(cs_bad, 2);
    assert_eq!(j_bad.get_u64("exit_code"), Some(2));

    // 4. Delete without --yes -> dry-run preview (file stays!); with --yes -> actually deleted!
    let copied_s = copied.to_string_lossy().into_owned();
    let (cd_dry, j_dry, _) = run_cli(&["--root", &root_s, "delete", "--sources", &copied_s]);
    assert_eq!(cd_dry, 0);
    assert_eq!(j_dry.get_bool("dry_run"), Some(true));
    assert!(copied.exists(), "delete without --yes must not delete file");

    let (cd_yes, j_yes, _) = run_cli(&[
        "--root",
        &root_s,
        "--yes",
        "delete",
        "--sources",
        &copied_s,
    ]);
    assert_eq!(cd_yes, 0);
    assert_eq!(j_yes.get_bool("dry_run"), Some(false));
    assert!(!copied.exists(), "delete with --yes must remove file");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_pack_iso_inspect_iso_pack_sfx_extract_sfx_and_fastcdc() {
    let root = temp_dir("packaging");
    let src = root.join("Bundle");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("說明.txt"), "SuperCopy CLI ISO+SFX 中文測試!".repeat(50)).unwrap();

    let src_s = src.to_string_lossy().into_owned();
    let iso = root.join("out.iso");
    let iso_s = iso.to_string_lossy().into_owned();
    let (c_iso, _, _) = run_cli(&[
        "pack-iso",
        "--sources",
        &src_s,
        "--out",
        &iso_s,
        "--label",
        "AgentDisc",
    ]);
    assert_eq!(c_iso, 0);

    let (c_insp, j_insp, _) = run_cli(&["inspect-iso", "--iso", &iso_s]);
    assert_eq!(c_insp, 0);
    assert_eq!(
        j_insp.get("data").and_then(|d| d.get_bool("has_joliet_level3")),
        Some(true)
    );
    assert_eq!(
        j_insp.get("data").and_then(|d| d.get_u64("file_count")),
        Some(1)
    );

    let sfx = root.join("pkg.exe");
    let sfx_s = sfx.to_string_lossy().into_owned();
    let sfx_out = root.join("sfx_out");
    let sfx_out_s = sfx_out.to_string_lossy().into_owned();
    let (c_sfx, _, _) = run_cli(&["pack-sfx", "--sources", &src_s, "--out", &sfx_s]);
    assert_eq!(c_sfx, 0);
    let (c_ext, _, _) = run_cli(&["extract-sfx", "--sfx", &sfx_s, "--dest", &sfx_out_s]);
    assert_eq!(c_ext, 0);
    assert_eq!(
        std::fs::read(sfx_out.join("Bundle\\說明.txt")).unwrap(),
        std::fs::read(src.join("說明.txt")).unwrap()
    );

    // FastCDC shifted-file delta CLI command
    let mut s = 0x1234_5678_9ABC_DEF0u64;
    let old_bytes: Vec<u8> = (0..512 * 1024)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            (s >> 33) as u8
        })
        .collect();
    let mut new_bytes = b"PREPENDED_HEADER".to_vec();
    new_bytes.extend_from_slice(&old_bytes);
    let old_p = root.join("old.bin");
    let new_p = root.join("new.bin");
    let out_p = root.join("rebuilt.bin");
    std::fs::write(&old_p, &old_bytes).unwrap();
    std::fs::write(&new_p, &new_bytes).unwrap();
    let (c_cdc, j_cdc, _) = run_cli(&[
        "fastcdc",
        "--old",
        &old_p.to_string_lossy(),
        "--new",
        &new_p.to_string_lossy(),
        "--out",
        &out_p.to_string_lossy(),
        "--avg-bits",
        "13",
    ]);
    assert_eq!(c_cdc, 0);
    assert_eq!(j_cdc.get_bool("ok"), Some(true));
    assert_eq!(std::fs::read(&out_p).unwrap(), new_bytes);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_mcp_subcommand_speaks_live_jsonrpc_over_stdio() {
    let mut child = Command::new(cli_exe())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn supercopy-cli mcp");

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}}"
        )
        .unwrap();
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"name\":\"supercopy_diagnostics\",\"arguments\":{{}}}}}}"
        )
        .unwrap();
    }

    let out = child.wait_with_output().expect("wait mcp child");
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "expected 3 JSON-RPC responses, got: {lines:?}");

    let init = parse_json(lines[0]).unwrap();
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get_str("name")),
        Some("supercopy")
    );
    let diag = parse_json(lines[2]).unwrap();
    assert_eq!(
        diag.get("result").and_then(|r| r.get_bool("isError")),
        Some(false)
    );
}
