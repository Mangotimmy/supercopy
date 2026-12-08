//! SuperCopy process entry point — faithful port of `src/main.cpp`.
//!
//! Initialization order is unchanged from the C++ implementation:
//! 1. `InitCommonControlsEx(ICC_STANDARD_CLASSES)` for TaskDialog and themed controls
//!    (the embedded `src/app.manifest` activates Common Controls v6 and declares the
//!    per-monitor-v2/Windows-7-compatible DPI awareness, so no Win10-only API is imported);
//! 2. `CoInitializeEx` with `COINIT_APARTMENTTHREADED` for `IFileOpenDialog`/`IShellLinkW`;
//! 3. hidden `--install-shell`/`--uninstall-shell` maintenance entry points;
//! 4. `supercopy::ui::main_window::run` (window creation, message loop / self-test).

#![windows_subsystem = "windows"]

use std::mem::size_of;
use std::process::ExitCode;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};

use supercopy::core::path_utils::to_wide;
use supercopy::platform::shell::ShellIntegration;
use supercopy::platform::Settings;
use supercopy::ui::main_window::{self, CommandLineOptions};

/// Returns `true` when `STD_OUTPUT_HANDLE` is a usable handle (console or redirected file).
///
/// A GUI-subsystem process started from Explorer has no console and no redirected handles;
/// writing to stdout would be lost, so the caller falls back to a log file plus a message box.
fn stdout_available() -> bool {
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    unsafe {
        match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(handle) => !handle.is_invalid() && !handle.0.is_null(),
            Err(_) => false,
        }
    }
}

/// Emits CLI/diagnostic text.
///
/// The text is always persisted to a log first, then printed to stdout when a handle exists.
/// Only a truly windowed launch (no console, no redirection) falls back to a message box, so
/// `--check-firewall` / `--self-check` never block an automated caller.
fn emit_cli_text(title: &str, text: &str) {
    let logged = supercopy::platform::diagnostics::write_log("SuperCopy", title, text);
    if stdout_available() {
        println!("\n{text}");
        if let Some(path) = &logged {
            println!("\nlog: {}", path.display());
        }
        return;
    }

    let mut summary = text.trim().to_string();
    if summary.chars().count() > 1200 {
        summary = summary.chars().take(1200).collect::<String>();
        summary.push_str("\n…");
    }
    if let Some(path) = &logged {
        summary.push_str(&format!("\n\n完整輸出：{}", path.display()));
    }
    let title_w = to_wide(title);
    let text_w = to_wide(&summary);
    unsafe {
        let _ = MessageBoxW(
            HWND::default(),
            PCWSTR::from_raw(text_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn format_help_text() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let build_date = option_env!("SUPERCOPY_BUILD_DATE").unwrap_or("2026");
    format!(
        "SuperCopy v{ver} (Build {build_date})\n\
         Native Windows Direct2D High-Speed File Copy / Move / LAN P2P Utility\n\
         \n\
         USAGE:\n\
           SuperCopy.exe [OPTIONS]\n\
         \n\
         GENERAL & UI:\n\
           -h, --help, /?              Show this command-line help message\n\
           -V, --version               Show SuperCopy version and build date\n\
           --settings-dialog           Open the Settings dialog directly\n\
           --tray                      Start minimized in the Windows System Tray\n\
           --portable                  Store settings next to SuperCopy.exe (Portable Mode)\n\
           --auto-close                Close automatically when transfer completes\n\
         \n\
         TRANSFER & FILE OPERATIONS:\n\
           --sources <p1> [p2 ...]     Source file(s) or folder(s) to copy/move/delete\n\
           --dest <dir>                Destination directory (--dest=<dir>)\n\
           --copy-mode <mode>          Transfer mode (diff|overwrite|sync|move|delete)\n\
           --move                      Move files (delete source after verified copy)\n\
           --move-no-overwrite         Move files without overwriting existing targets\n\
           --delete                    Delete specified --sources\n\
           --paste                     Paste sources from Windows clipboard\n\
           --no-confirm / --confirm    Skip or force confirmation dialog\n\
           --no-confirm-del            Skip delete confirmation prompt\n\
           --job=<name> (/job=<name>)  Run a saved Job Manager task by name\n\
         \n\
         HEADLESS CLI, VERIFICATION & REPORTS:\n\
           --diff-preview              Preview planned file operations without copying\n\
           --json-progress             Emit NDJSON progress events to stdout\n\
           --preflight                 Run free-space & permission preflight checks\n\
           --dedupe                    Deduplicate matching files across sources\n\
           --auto-pause-network        Auto-pause when network share disconnects\n\
           --journal <path>            Write transfer journal log\n\
           --undo-log <path>           Record transaction log for later rollback\n\
           --undo <path>               Roll back a recorded transaction log\n\
           --manifest-create <path>    Generate SHA-256 verification manifest\n\
           --manifest-scrub <path>     Verify files against an existing manifest\n\
           --report-html <path>        Export transfer report as HTML\n\
           --report-csv <path>         Export transfer report as CSV\n\
           --pack-sfx <out.exe>        Package --sources into a Self-Hosting SFX executable\n\
           --pack-iso <out.iso>        Package --sources into a mountable ISO 9660 + Joliet image\n\
           --iso-label <label>         Volume label for --pack-iso (default: SUPERCOPY)\n\
           --skip-build-caches         Exclude node_modules/target/.vs/.git when packing SFX/ISO\n\
           --no-sfx / --silent         Bypass or run SFX auto-extraction silently\n\
         \n\
         AGENT CLI & MCP MODE:\n\
           cli <cmd> [options]         Run unified Agent CLI subcommand (or use SuperCopyCLI.exe)\n\
           SuperCopyCLI.exe schema     Print machine-readable command & exit-code schema (JSON)\n\
           SuperCopyCLI.exe mcp        Start zero-crate MCP JSON-RPC 2.0 stdio server\n\
         \n\
         INSTALLATION & SHELL INTEGRATION:\n\
           --install                   Install SuperCopy into %LOCALAPPDATA%\\Programs\\SuperCopy\n\
           --uninstall                 Uninstall SuperCopy and remove shortcuts/shell verbs\n\
           --install-shell             Register Explorer right-click context menu\n\
           --uninstall-shell           Remove Explorer right-click context menu\n\
         \n\
         WINDOWS FIREWALL (UAC):\n\
           --fix-firewall [--port N[,M]]  Authorize SuperCopy & ports 53318-53350 in Firewall\n\
                                        (a comma list also authorizes the fixed share-code port)\n\
           --remove-firewall           Remove all SuperCopy rules from Windows Firewall\n\
           --check-firewall [--port N[,M]] Print live Windows Firewall rule diagnostics (also logged);\n\
                                        defaults to the configured LAN + share-code ports\n\
           --self-check                Dump OS, elevation, ACL & firewall state to %TEMP%\n"
    )
}

/// Resolves the firewall ports for the headless CLI: explicit `--port N[,M]`, else the configured
/// LAN listener port plus the fixed WAN share-code port. The GUI passes both ports itself.
fn resolve_cli_firewall_ports(raw_args: &[String]) -> Vec<u16> {
    if let Some(raw) = raw_args
        .windows(2)
        .find(|w| w[0].eq_ignore_ascii_case("--port"))
        .map(|w| w[1].as_str())
    {
        let ports = supercopy::net_transfer::firewall::parse_port_list(raw);
        if !ports.is_empty() {
            return ports;
        }
    }
    let configured: Vec<u16> = Settings::load()
        .map(|settings| vec![settings.lan_tcp_port, settings.lan_share_code_port])
        .unwrap_or_default()
        .into_iter()
        .filter(|port| *port >= 1024)
        .collect();
    let mut ports: Vec<u16> = Vec::new();
    for port in configured {
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    if ports.is_empty() {
        ports.push(supercopy::net_transfer::discovery::DEFAULT_LAN_PORT);
    }
    ports
}

fn install_crash_and_panic_hooks() {
    // 1. Rust panic hook: writes thread/location/message to `%APPDATA%\SuperCopy\logs` and Console.
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let report = format!("Panic on thread 0x{tid:x} at {loc}: {msg}");
        supercopy::platform::console::log_error("CRASH", &report);
        let _ = supercopy::platform::diagnostics::write_log("SuperCopy", "panic-crash", &report);
    }));

    // 2. Win32 top-level SEH filter: records native access violations / stack overflows before exit.
    #[repr(C)]
    struct RawExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *const RawExceptionRecord,
        exception_address: *const core::ffi::c_void,
    }
    #[repr(C)]
    struct RawExceptionPointers {
        exception_record: *const RawExceptionRecord,
        context_record: *const core::ffi::c_void,
    }
    type RawTopLevelFilter = unsafe extern "system" fn(*const RawExceptionPointers) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<RawTopLevelFilter>) -> Option<RawTopLevelFilter>;
    }
    unsafe extern "system" fn seh_filter(info: *const RawExceptionPointers) -> i32 {
        let (code, addr) = if !info.is_null() {
            let rec = unsafe { (*info).exception_record };
            if !rec.is_null() {
                unsafe { ((*rec).exception_code, (*rec).exception_address as usize) }
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let module_info = if addr != 0 {
            use windows::Win32::Foundation::HMODULE;
            use windows::Win32::System::LibraryLoader::{
                GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            };
            let mut hmod = HMODULE::default();
            let ok = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR::from_raw(addr as *const u16),
                    &mut hmod,
                )
            };
            if ok.is_ok() && !hmod.is_invalid() {
                let mut buf = [0u16; 260];
                let n = unsafe { GetModuleFileNameW(hmod, &mut buf) } as usize;
                let base = hmod.0 as usize;
                let off = addr.saturating_sub(base);
                let path = String::from_utf16_lossy(&buf[..n]);
                let name = path.rsplit('\\').next().unwrap_or(&path);
                format!(" [{name}+0x{off:X}]")
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let report = format!(
            "Unhandled Win32 SEH exception 0x{code:08X} at 0x{addr:016X}{module_info} (thread 0x{tid:x})"
        );
        supercopy::platform::console::log_error("CRASH", &report);
        let _ = supercopy::platform::diagnostics::write_log("SuperCopy", "seh-crash", &report);
        0 // EXCEPTION_CONTINUE_SEARCH
    }
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(seh_filter));
    }
}

fn main() -> ExitCode {
    install_crash_and_panic_hooks();
    let raw_args: Vec<String> = std::env::args().collect();

    // Process-isolated live debug console viewer (`SuperCopy.exe --console-viewer <pipe_name>`).
    // Runs in its own process so clicking `X` on the terminal never terminates the main app.
    if raw_args
        .get(1)
        .map(|a| a.eq_ignore_ascii_case("--console-viewer"))
        .unwrap_or(false)
    {
        if let Some(pipe_name) = raw_args.get(2) {
            let code = supercopy::platform::console::run_console_viewer(pipe_name);
            return ExitCode::from(code);
        }
        return ExitCode::from(1);
    }

    // Unified Agent CLI subcommand mode (`SuperCopy.exe cli <subcommand> ...`) sharing the
    // exact same dispatcher as the synchronous console-subsystem `SuperCopyCLI.exe`.
    if raw_args
        .get(1)
        .map(|a| a.eq_ignore_ascii_case("cli"))
        .unwrap_or(false)
    {
        let code = supercopy::platform::agent_cli::run_cli_args(&raw_args[2..]);
        return ExitCode::from(code);
    }

    if raw_args.iter().skip(1).any(|a| {
        a.eq_ignore_ascii_case("--help") || a == "-h" || a == "/?" || a.eq_ignore_ascii_case("/help")
    }) {
        emit_cli_text("SuperCopy — Command Line Help", &format_help_text());
        return ExitCode::SUCCESS;
    }
    if raw_args.iter().skip(1).any(|a| a.eq_ignore_ascii_case("--version") || a == "-V") {
        let ver = env!("CARGO_PKG_VERSION");
        let build_date = option_env!("SUPERCOPY_BUILD_DATE").unwrap_or("2026");
        emit_cli_text(
            "SuperCopy Version",
            &format!("SuperCopy v{ver} (Build {build_date})"),
        );
        return ExitCode::SUCCESS;
    }
    if raw_args.iter().skip(1).any(|a| a.eq_ignore_ascii_case("--self-check")) {
        let report = supercopy::platform::self_check::run();
        emit_cli_text("SuperCopy Self-Check", &report);
        return ExitCode::SUCCESS;
    }
    if raw_args.iter().skip(1).any(|a| a.eq_ignore_ascii_case("--check-firewall")) {
        let ports = resolve_cli_firewall_ports(&raw_args);
        let mut report = String::new();
        for (index, port) in ports.iter().enumerate() {
            if index > 0 {
                report.push('\n');
            }
            report.push_str(&supercopy::net_transfer::firewall::diagnose_firewall_for_port(*port));
        }
        emit_cli_text("SuperCopy Firewall Diagnostic", &report);
        return ExitCode::SUCCESS;
    }

    // Hidden UAC-elevated helper entry point for standard Windows Defender Firewall rule registration/cleanup.
    if raw_args.iter().any(|a| a.eq_ignore_ascii_case("--remove-firewall")) {
        return match supercopy::net_transfer::firewall::remove_all_supercopy_firewall_rules_elevated() {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    if raw_args.iter().any(|a| a.eq_ignore_ascii_case("--fix-firewall")) {
        let ports = resolve_cli_firewall_ports(&raw_args);
        return match supercopy::net_transfer::firewall::apply_firewall_rules_elevated_in_process_for_ports(
            &ports,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    // Common Controls v6 (activated by the embedded manifest) provides TaskDialog and themed
    // controls.
    let common_controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES,
    };
    // SAFETY: the structure is initialized and lives for the duration of the call.
    unsafe {
        let _ = InitCommonControlsEx(&common_controls);
    }

    // COM is needed for IFileOpenDialog (Add Files / Add Folder / Browse) and ShellLink.
    // SAFETY: no preconditions; the apartment is uninitialized below on success.
    let com_result =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };

    let options = CommandLineOptions::parse_command_line();

    if options.portable_mode {
        supercopy::platform::portable::set_portable_mode_override(true);
    }

    if let Some(code) = try_run_headless_cli(&options) {
        if com_result.is_ok() {
            unsafe { CoUninitialize() };
        }
        return ExitCode::from(code);
    }

    // Self-Hosting SFX auto-extraction: if this executable carries an appended `SCPYSFX!` footer,
    // extract its payload to a sibling folder (or `--dest`) with our Fluent progress window.
    if !options.no_sfx && !options.install_app && !options.uninstall_app && !options.install_shell && !options.uninstall_shell {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Ok(Some(footer)) = supercopy::core::sfx::detect_sfx_footer(&exe_path) {
                let dest_override = if options.destination.is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(&options.destination))
                };
                let code = supercopy::ui::sfx_window::run_sfx_self_extract(
                    &exe_path,
                    &footer,
                    dest_override.as_deref(),
                    options.silent,
                    !options.silent,
                );
                if com_result.is_ok() {
                    unsafe { CoUninitialize() };
                }
                return ExitCode::from(code);
            }
        }
    }

    // Application self-installation / uninstallation (docs/function.md section 6).
    //
    // `--install` copies the executable into %LOCALAPPDATA%\Programs\SuperCopy, registers the
    // Explorer verbs described by the CURRENT Settings, and creates Start Menu (+ Desktop, when
    // the Explorer integration master switch allows it) shortcuts pointing at the installed copy.
    // `--uninstall` removes the verbs, shortcuts and installed folder but leaves
    // %APPDATA%\SuperCopy (settings, jobs, licence state, logs) in place. Both report every step
    // and return a nonzero exit code when anything failed.
    if options.install_app {
        let (settings, settings_error) = match Settings::load() {
            Ok(settings) => (settings, String::new()),
            Err(error) => (Settings::defaults(), error),
        };
        let mut report = ShellIntegration::install_application(&settings);
        if !settings_error.is_empty() {
            report.notes.push(format!(
                "The current Settings could not be read ({settings_error}); the default Settings were used, so the Explorer integration is registered only if \"shellEnabled\" is on."
            ));
        }
        let exit_code = ShellIntegration::report_maintenance(&report);
        if com_result.is_ok() {
            unsafe { CoUninitialize() };
        }
        return ExitCode::from((exit_code as u32 & 0xFF) as u8);
    }

    if options.uninstall_app {
        let report = ShellIntegration::uninstall_application();
        let exit_code = ShellIntegration::report_maintenance(&report);
        if com_result.is_ok() {
            unsafe { CoUninitialize() };
        }
        return ExitCode::from((exit_code as u32 & 0xFF) as u8);
    }

    // Hidden maintenance entry points used by verification (and usable manually).
    if options.install_shell || options.uninstall_shell {
        let result = if options.install_shell {
            ShellIntegration::install()
        } else {
            ShellIntegration::uninstall()
        };
        if com_result.is_ok() {
            // SAFETY: CoInitializeEx succeeded on this thread.
            unsafe { CoUninitialize() };
        }
        return ExitCode::from(if result.is_ok() { 0 } else { 1 });
    }

    supercopy::platform::toast::set_app_user_model_id();
    let exit_code = main_window::run(options);

    // Release per-thread COM caches before the apartment goes away: the Rust TLS destructors run
    // after `main` returns and would otherwise `Release` COM/graphics objects after
    // `CoUninitialize`, which can fault during process teardown.
    supercopy::ui::accessibility::release_thread_accessibility_services();
    if com_result.is_ok() {
        // SAFETY: CoInitializeEx succeeded on this thread.
        unsafe { CoUninitialize() };
    }
    ExitCode::from((exit_code as u32 & 0xFF) as u8)
}

fn try_run_headless_cli(options: &CommandLineOptions) -> Option<u8> {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use supercopy::core::dedupe::{dedupe_directories, DedupeOptions};
    use supercopy::core::diff_preview::compute_diff_preview_for_sources;
    use supercopy::core::engine::CopyEngine;
    use supercopy::core::hash::HashAlgo;
    use supercopy::core::json_api::{
        format_completed_event, format_progress_event, format_started_event, HeadlessExitCode,
    };
    use supercopy::core::manifest::{create_manifest, scrub_manifest};
    use supercopy::core::path_utils::scan_directory;
    use supercopy::core::preflight::run_preflight_check;
    use supercopy::core::report::{RunReport, RunReportEntry};
    use supercopy::core::types::{CopyOptions, CopyProgress, JobItem, JobKind, TransferMode};
    use supercopy::core::undo::rollback_transaction;
    use supercopy::platform::network_monitor::{NetworkGuard, NetworkMonitorConfig, NetworkTarget};

    if !options.pack_sfx_path.is_empty() {
        if options.sources.is_empty() {
            eprintln!("--pack-sfx requires --sources");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let srcs: Vec<PathBuf> = options.sources.iter().map(PathBuf::from).collect();
        return Some(
            match supercopy::core::sfx::create_sfx_executable(
                &srcs,
                Path::new(&options.pack_sfx_path),
                None,
                options.skip_build_caches,
                &mut |_| {},
            ) {
                Ok(s) => {
                    println!(
                        "sfx created: files={} dirs={} uncompressed={} payload={} total={}",
                        s.files_packed,
                        s.dirs_packed,
                        s.uncompressed_bytes,
                        s.compressed_payload_bytes,
                        s.total_output_bytes
                    );
                    HeadlessExitCode::Success as u8
                }
                Err(e) => {
                    eprintln!("sfx pack failed: {e}");
                    HeadlessExitCode::RuntimeError as u8
                }
            },
        );
    }

    if !options.pack_iso_path.is_empty() {
        if options.sources.is_empty() {
            eprintln!("--pack-iso requires --sources");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let srcs: Vec<PathBuf> = options.sources.iter().map(PathBuf::from).collect();
        let iso_opts = supercopy::core::iso_writer::IsoOptions {
            volume_label: if options.iso_label.is_empty() {
                "SUPERCOPY".to_string()
            } else {
                options.iso_label.clone()
            },
            skip_build_caches: options.skip_build_caches,
        };
        return Some(
            match supercopy::core::iso_writer::create_iso_image(
                &srcs,
                Path::new(&options.pack_iso_path),
                &iso_opts,
                &mut |_, _| {},
            ) {
                Ok(s) => {
                    println!(
                        "iso created: files={} dirs={} file_bytes={} iso_bytes={} sectors={}",
                        s.files_written,
                        s.directories_written,
                        s.total_file_bytes,
                        s.iso_bytes,
                        s.total_sectors
                    );
                    HeadlessExitCode::Success as u8
                }
                Err(e) => {
                    eprintln!("iso pack failed: {e}");
                    HeadlessExitCode::RuntimeError as u8
                }
            },
        );
    }

    if !options.undo_rollback_path.is_empty() {
        return Some(
            match rollback_transaction(Path::new(&options.undo_rollback_path), false) {
                Ok(rep) => {
                    println!(
                        "undo complete: reverted={} skipped={} errors={}",
                        rep.reverted,
                        rep.skipped,
                        rep.errors.len()
                    );
                    if rep.errors.is_empty() {
                        HeadlessExitCode::Success as u8
                    } else {
                        HeadlessExitCode::RuntimeError as u8
                    }
                }
                Err(e) => {
                    eprintln!("undo failed: {e}");
                    HeadlessExitCode::RuntimeError as u8
                }
            },
        );
    }

    if !options.manifest_create_path.is_empty() {
        let root = if !options.destination.is_empty() {
            options.destination.clone()
        } else if let Some(first) = options.sources.first() {
            first.clone()
        } else {
            eprintln!("--manifest-create requires --dest or --sources");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        };
        return Some(
            match create_manifest(
                &root,
                Path::new(&options.manifest_create_path),
                HashAlgo::Sha256,
                None,
                |_, _, _| {},
            ) {
                Ok(n) => {
                    println!("manifest created: {n} file(s)");
                    HeadlessExitCode::Success as u8
                }
                Err(e) => {
                    eprintln!("manifest create failed: {e}");
                    HeadlessExitCode::RuntimeError as u8
                }
            },
        );
    }

    if !options.manifest_scrub_path.is_empty() {
        let root = if !options.destination.is_empty() {
            options.destination.clone()
        } else if let Some(first) = options.sources.first() {
            first.clone()
        } else {
            eprintln!("--manifest-scrub requires --dest or --sources");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        };
        return Some(
            match scrub_manifest(
                &root,
                Path::new(&options.manifest_scrub_path),
                None,
                |_, _, _| {},
            ) {
                Ok(rep) => {
                    println!(
                        "manifest scrub: ok={} corrupted={} missing={}",
                        rep.verified_ok,
                        rep.corrupted.len(),
                        rep.missing.len()
                    );
                    if rep.corrupted.is_empty() && rep.missing.is_empty() {
                        HeadlessExitCode::Success as u8
                    } else {
                        HeadlessExitCode::VerificationMismatch as u8
                    }
                }
                Err(e) => {
                    eprintln!("manifest scrub failed: {e}");
                    HeadlessExitCode::RuntimeError as u8
                }
            },
        );
    }

    if options.diff_preview {
        if options.sources.is_empty() || options.destination.is_empty() {
            eprintln!("--diff-preview requires --sources and --dest");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let mut copy_opts = CopyOptions::default();
        copy_opts.transfer_mode = if options.move_requested {
            TransferMode::MoveOverwrite
        } else {
            TransferMode::DiffSizeDate
        };
        let preview =
            compute_diff_preview_for_sources(&options.sources, &options.destination, &copy_opts);
        if options.json_progress {
            println!("{}", preview.to_json());
        } else {
            print!("{}", preview.format_text(200));
        }
        return Some(HeadlessExitCode::Success as u8);
    }

    if options.preflight_check {
        if options.sources.is_empty() || options.destination.is_empty() {
            eprintln!("--preflight requires --sources and --dest");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let srcs: Vec<PathBuf> = options.sources.iter().map(PathBuf::from).collect();
        let report = run_preflight_check(&srcs, Path::new(&options.destination));
        print!("{}", report.format_summary());
        return Some(if report.has_blockers() {
            HeadlessExitCode::PreflightFailed as u8
        } else {
            HeadlessExitCode::Success as u8
        });
    }

    if options.dedupe_apply {
        if options.sources.is_empty() {
            eprintln!("--dedupe requires --sources");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let roots: Vec<PathBuf> = options.sources.iter().map(PathBuf::from).collect();
        let rep = dedupe_directories(
            &roots,
            &DedupeOptions {
                dry_run: false,
                ..DedupeOptions::default()
            },
        );
        println!(
            "dedupe: scanned={} groups={} linked={} bytes_reclaimed={} errors={}",
            rep.scanned_files,
            rep.duplicate_groups.len(),
            rep.linked_files,
            rep.bytes_reclaimed,
            rep.errors.len()
        );
        return Some(if rep.errors.is_empty() {
            HeadlessExitCode::Success as u8
        } else {
            HeadlessExitCode::RuntimeError as u8
        });
    }

    if options.json_progress {
        if options.sources.is_empty() || options.destination.is_empty() {
            eprintln!("--json-progress requires --sources and --dest");
            return Some(HeadlessExitCode::PreflightFailed as u8);
        }
        let kind = if options.move_requested {
            JobKind::Move
        } else {
            JobKind::Copy
        };
        let mut copy_opts = CopyOptions::default();
        copy_opts.transfer_mode = if options.move_requested {
            TransferMode::MoveOverwrite
        } else {
            TransferMode::DiffSizeDate
        };
        if !options.journal_path.is_empty() {
            copy_opts.resume_journal_path = Some(options.journal_path.clone());
        }
        if !options.undo_log_path.is_empty() {
            copy_opts.undo_log_path = Some(options.undo_log_path.clone());
        }

        // Build JobItem list from sources + destination.
        let mut items = Vec::new();
        let mut next_id = 1u64;
        let dst_trim = options.destination.trim_end_matches(['\\', '/']);
        for src in &options.sources {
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
        let total_bytes: u64 = items.iter().map(|i| i.size).sum();

        let last_progress = Arc::new(Mutex::new(CopyProgress::default()));
        let last_prog_cb = Arc::clone(&last_progress);
        let engine = Arc::new(Mutex::new(CopyEngine::new()));
        if let Ok(mut eng) = engine.lock() {
            eng.set_progress_callback(Some(Arc::new(move |progress| {
                println!("{}", format_progress_event(&progress));
                if let Ok(mut lp) = last_prog_cb.lock() {
                    *lp = progress.clone();
                }
            })));
        }

        let _net_guard = if options.auto_pause_network {
            NetworkTarget::from_path(&options.destination).map(|target| {
                let eng_p = Arc::clone(&engine);
                let eng_r = Arc::clone(&engine);
                NetworkGuard::start(
                    target,
                    NetworkMonitorConfig::default(),
                    move || {
                        if let Ok(e) = eng_p.lock() {
                            e.pause();
                        }
                    },
                    move || {
                        if let Ok(e) = eng_r.lock() {
                            e.resume();
                        }
                    },
                )
            })
        } else {
            None
        };

        println!(
            "{}",
            format_started_event(items.len(), total_bytes, &format!("{kind:?}"))
        );

        let started = std::time::Instant::now();
        let started_ok = engine
            .lock()
            .map(|mut e| e.start(&items, &copy_opts))
            .unwrap_or(false);
        if !started_ok {
            eprintln!("failed to start copy engine");
            return Some(HeadlessExitCode::RuntimeError as u8);
        }
        // Poll without holding the engine mutex so NetworkGuard can pause/resume cleanly.
        loop {
            let st = engine
                .lock()
                .map(|e| e.state())
                .unwrap_or(supercopy::core::state_machine::EngineState::Failed);
            if matches!(
                st,
                supercopy::core::state_machine::EngineState::Completed
                    | supercopy::core::state_machine::EngineState::Cancelled
                    | supercopy::core::state_machine::EngineState::Failed
                    | supercopy::core::state_machine::EngineState::Idle
            ) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let final_state = engine
            .lock()
            .map(|e| e.state())
            .unwrap_or(supercopy::core::state_machine::EngineState::Failed);
        let final_progress = last_progress
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default();
        let code = HeadlessExitCode::from_engine_state(final_state, final_progress.failed_files);
        println!("{}", format_completed_event(final_state, &final_progress, code));

        if !options.report_html_path.is_empty() || !options.report_csv_path.is_empty() {
            let entries: Vec<RunReportEntry> = items
                .iter()
                .map(|i| RunReportEntry {
                    source: i.source.clone(),
                    destination: i.destination.clone(),
                    bytes: i.size,
                    status: format!("{code:?}"),
                    sha256: None,
                    error: None,
                })
                .collect();
            let report = RunReport {
                run_id: format!("cli-{}", supercopy::platform::activation::unix_now()),
                timestamp_utc: format!("{}", supercopy::platform::activation::unix_now()),
                mode: format!("{kind:?}"),
                total_files: final_progress.total_files,
                completed_files: final_progress.completed_files,
                failed_files: final_progress.failed_files,
                skipped_files: final_progress.skipped_files,
                total_bytes: final_progress.total_bytes,
                elapsed_ms: started.elapsed().as_millis() as u64,
                entries,
            };
            if !options.report_html_path.is_empty() {
                let _ = report.export_html(Path::new(&options.report_html_path));
            }
            if !options.report_csv_path.is_empty() {
                let _ = report.export_csv(Path::new(&options.report_csv_path));
            }
        }
        return Some(code as u8);
    }

    None
}
