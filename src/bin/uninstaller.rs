#![windows_subsystem = "windows"]
//! Standalone uninstaller installed as `SuperCopyUninstall.exe`.
//!
//! It is a small binary (no application payload) so an installed copy does not ship a second 4 MB
//! executable. The actual removal work lives in `platform::uninstall` so this binary and the
//! installer's `--uninstall` compatibility path cannot drift apart.
//!
//! - no arguments (double-click): confirm, uninstall, report
//! - `--uninstall`: identical (matches the registry `UninstallString`)
//! - `--silent`: no dialogs, exit code reports failures

use std::process::ExitCode;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MESSAGEBOX_STYLE,
};

use supercopy::core::path_utils::to_wide;

fn message(title: &str, text: &str, flags: MESSAGEBOX_STYLE) -> i32 {
    let title_w = to_wide(title);
    let text_w = to_wide(text);
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR::from_raw(text_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            flags,
        )
    }
    .0
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();

    if args
        .iter()
        .skip(1)
        .any(|arg| arg.eq_ignore_ascii_case("--help") || arg == "-h" || arg == "/?")
    {
        let help = format!(
            "SuperCopy Uninstaller v{}\n\nUSAGE:\n  SuperCopyUninstall.exe [OPTIONS]\n\nOPTIONS:\n  --uninstall   Uninstall SuperCopy (default)\n  --silent      No dialogs; exit code reports failures\n  -h, --help    Show this help\n",
            env!("CARGO_PKG_VERSION")
        );
        message("SuperCopy Uninstaller — Help", &help, MB_OK | MB_ICONINFORMATION);
        return ExitCode::SUCCESS;
    }

    let silent = args
        .iter()
        .any(|arg| arg.eq_ignore_ascii_case("--silent"));

    if !silent {
        let answer = message(
            "SuperCopy 解除安裝",
            "確定要解除安裝 SuperCopy 嗎？\n(您的設定檔與站點資料會保留在 %APPDATA%)",
            MB_YESNO | MB_ICONQUESTION,
        );
        if answer != IDYES.0 {
            return ExitCode::SUCCESS;
        }
    }

    let report = supercopy::platform::uninstall::perform();

    if silent {
        if report.succeeded() {
            println!("SuperCopy uninstalled.");
            return ExitCode::SUCCESS;
        }
        println!(
            "SuperCopy uninstalled with {} problem(s):",
            report.errors.len()
        );
        for error in &report.errors {
            println!("  {error}");
        }
        return ExitCode::from(1);
    }

    let done = if report.succeeded() {
        "SuperCopy 已成功解除安裝。".to_string()
    } else {
        format!(
            "SuperCopy 已解除安裝，但有 {} 個項目未完成：\n• {}\n\n詳細記錄：{}",
            report.errors.len(),
            report.errors.join("\n• "),
            report
                .log_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "（無法寫入記錄）".to_string())
        )
    };
    message("SuperCopy 解除安裝", &done, MB_OK | MB_ICONINFORMATION);

    if report.succeeded() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
