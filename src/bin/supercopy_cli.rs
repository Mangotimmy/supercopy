//! SuperCopy Console-Subsystem Agent CLI & Zero-Crate MCP Server (`SuperCopyCLI.exe`).
//!
//! Unlike `SuperCopy.exe` (`#![windows_subsystem = "windows"]`), this binary uses the standard
//! Windows console subsystem so PowerShell, cmd, CI runners, and AI agents block synchronously,
//! capture `stdout`/`stderr` pipes cleanly, and read exact deterministic exit codes (`0..=5`).

use std::process::ExitCode;

use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};

fn main() -> ExitCode {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = supercopy::platform::agent_cli::run_cli_args(&args);
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    ExitCode::from(code)
}
