#![windows_subsystem = "windows"]
//! Native Windows 11 Fluent App Installer & Uninstaller for SuperCopy (`SuperCopySetup.exe`).
//!
//! - Per-Monitor DPI aware with dynamic `WM_DPICHANGED` rescaling (100%–250% DPI).
//! - Non-admin friendly (`asInvoker` manifest): installs cleanly into
//!   `%LOCALAPPDATA%\Programs\SuperCopy` with zero UAC prompt, and automatically offers
//!   UAC elevation only if the user selects a protected folder such as `C:\Program Files`.
//! - Custom dark-mode Fluent checkboxes, buttons, card container, and embedded app icon.
//! - Supports `--uninstall` for clean one-click removal.

use std::ffi::c_void;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC,
    GetDeviceCaps, InvalidateRect, LineTo, MoveToEx, ReleaseDC, RoundRect, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH,
    HDC, HFONT, HGDIOBJ, LOGPIXELSX, OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Shell::{IShellLinkW, ShellExecuteW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;

use supercopy::core::path_utils::to_wide;
use supercopy::platform::shell::ShellIntegration;
use supercopy::ui::i18n::{detect_system_language, set_current_language, Language};
use supercopy::ui::theme::draw_fluent_button;

/// Localized installer strings for all 6 supported languages following Windows UI language.
fn tr(lang: Language, key: &str) -> &'static str {
    if key == "opt_explorer" {
        return match lang {
            Language::TraditionalChineseTw | Language::TraditionalChineseHk => "整合檔案總管右鍵選單",
            Language::SimplifiedChinese => "集成资源管理器右键菜单",
            Language::Japanese => "エクスプローラーの右クリックメニューに統合",
            Language::German => "In Explorer-Kontextmenü integrieren",
            _ => "Integrate Explorer Context Menu",
        };
    }
    match (lang, key) {
        (Language::TraditionalChineseTw, "win_title") => "SuperCopy 安裝程式",
        (Language::TraditionalChineseHk, "win_title") => "SuperCopy 安裝程式",
        (Language::SimplifiedChinese, "win_title") => "SuperCopy 安装程序",
        (Language::Japanese, "win_title") => "SuperCopy インストーラー",
        (Language::German, "win_title") => "SuperCopy-Installer",
        (_, "win_title") => "SuperCopy Setup",

        (Language::TraditionalChineseTw, "header_install") => "安裝 SuperCopy",
        (Language::TraditionalChineseHk, "header_install") => "安裝 SuperCopy",
        (Language::SimplifiedChinese, "header_install") => "安装 SuperCopy",
        (Language::Japanese, "header_install") => "SuperCopy のインストール",
        (Language::German, "header_install") => "SuperCopy installieren",
        (_, "header_install") => "Install SuperCopy",

        (Language::TraditionalChineseTw, "header_done") => "SuperCopy 安裝完成！",
        (Language::TraditionalChineseHk, "header_done") => "SuperCopy 安裝完成！",
        (Language::SimplifiedChinese, "header_done") => "SuperCopy 安装完成！",
        (Language::Japanese, "header_done") => "SuperCopy のインストールが完了しました！",
        (Language::German, "header_done") => "Installation abgeschlossen!",
        (_, "header_done") => "SuperCopy Installation Complete!",

        (Language::TraditionalChineseTw, "subtitle") => "原生 Windows 11 極速檔案傳輸與遠端管理工具",
        (Language::TraditionalChineseHk, "subtitle") => "原生 Windows 11 極速檔案傳輸與遠端管理工具",
        (Language::SimplifiedChinese, "subtitle") => "原生 Windows 11 极速文件传输与远程管理工具",
        (Language::Japanese, "subtitle") => "ネイティブ Windows 11 高速ファイル転送・リモート管理ツール",
        (Language::German, "subtitle") => "Natives Windows-11-Werkzeug für schnelle Dateiübertragung",
        (_, "subtitle") => "Native Windows 11 High-Speed File Transfer & Remote Tool",

        (Language::TraditionalChineseTw, "dir_label") => "安裝資料夾：",
        (Language::TraditionalChineseHk, "dir_label") => "安裝資料夾：",
        (Language::SimplifiedChinese, "dir_label") => "安装文件夹：",
        (Language::Japanese, "dir_label") => "インストール先フォルダ：",
        (Language::German, "dir_label") => "Installationsordner:",
        (_, "dir_label") => "Install Folder:",

        (Language::TraditionalChineseTw, "browse") => "瀏覽...",
        (Language::TraditionalChineseHk, "browse") => "瀏覽...",
        (Language::SimplifiedChinese, "browse") => "浏览...",
        (Language::Japanese, "browse") => "参照...",
        (Language::German, "browse") => "Durchsuchen...",
        (_, "browse") => "Browse...",

        (Language::TraditionalChineseTw, "opt_desktop") => "建立桌面捷徑 (Desktop Shortcut)",
        (Language::TraditionalChineseHk, "opt_desktop") => "建立桌面捷徑 (Desktop Shortcut)",
        (Language::SimplifiedChinese, "opt_desktop") => "创建桌面快捷方式 (Desktop Shortcut)",
        (Language::Japanese, "opt_desktop") => "デスクトップショートカットを作成",
        (Language::German, "opt_desktop") => "Desktop-Verknüpfung erstellen",
        (_, "opt_desktop") => "Create Desktop Shortcut",

        (Language::TraditionalChineseTw, "opt_startmenu") => "建立開始功能表捷徑 (Start Menu)",
        (Language::TraditionalChineseHk, "opt_startmenu") => "建立開始功能表捷徑 (Start Menu)",
        (Language::SimplifiedChinese, "opt_startmenu") => "创建开始菜单快捷方式 (Start Menu)",
        (Language::Japanese, "opt_startmenu") => "スタートメニューにショートカットを作成",
        (Language::German, "opt_startmenu") => "Startmenü-Verknüpfung erstellen",
        (_, "opt_startmenu") => "Create Start Menu Shortcut",

        (Language::TraditionalChineseTw, "opt_launch") => "完成後立即啟動 SuperCopy",
        (Language::TraditionalChineseHk, "opt_launch") => "完成後立即啟動 SuperCopy",
        (Language::SimplifiedChinese, "opt_launch") => "完成后立即启动 SuperCopy",
        (Language::Japanese, "opt_launch") => "完了後に SuperCopy を今すぐ起動する",
        (Language::German, "opt_launch") => "SuperCopy nach Abschluss starten",
        (_, "opt_launch") => "Launch SuperCopy now",

        (Language::TraditionalChineseTw, "opt_autostart") => "開機時自動啟動 SuperCopy（常駐系統匣）",
        (Language::TraditionalChineseHk, "opt_autostart") => "開機時自動啟動 SuperCopy（常駐系統匣）",
        (Language::SimplifiedChinese, "opt_autostart") => "开机时自动启动 SuperCopy（常驻托盘）",
        (Language::Japanese, "opt_autostart") => "Windows 起動時に SuperCopy を自動起動（トレイ常駐）",
        (Language::German, "opt_autostart") => "SuperCopy beim Windows-Start automatisch starten",
        (_, "opt_autostart") => "Launch SuperCopy automatically when Windows starts",

        (Language::TraditionalChineseTw, "btn_install") => "立即安裝",
        (Language::TraditionalChineseHk, "btn_install") => "立即安裝",
        (Language::SimplifiedChinese, "btn_install") => "立即安装",
        (Language::Japanese, "btn_install") => "今すぐインストール",
        (Language::German, "btn_install") => "Installieren",
        (_, "btn_install") => "Install",

        (Language::TraditionalChineseTw, "btn_upgrade") => "立即升級",
        (Language::TraditionalChineseHk, "btn_upgrade") => "立即升級",
        (Language::SimplifiedChinese, "btn_upgrade") => "立即升级",
        (Language::Japanese, "btn_upgrade") => "今すぐアップグレード",
        (Language::German, "btn_upgrade") => "Aktualisieren",
        (_, "btn_upgrade") => "Upgrade",

        (Language::TraditionalChineseTw, "btn_reinstall") => "重新安裝",
        (Language::TraditionalChineseHk, "btn_reinstall") => "重新安裝",
        (Language::SimplifiedChinese, "btn_reinstall") => "重新安装",
        (Language::Japanese, "btn_reinstall") => "再インストール",
        (Language::German, "btn_reinstall") => "Neu installieren",
        (_, "btn_reinstall") => "Reinstall",

        (Language::TraditionalChineseTw, "btn_repair") => "立即修復",
        (Language::TraditionalChineseHk, "btn_repair") => "立即修復",
        (Language::SimplifiedChinese, "btn_repair") => "立即修复",
        (Language::Japanese, "btn_repair") => "修復する",
        (Language::German, "btn_repair") => "Reparieren",
        (_, "btn_repair") => "Repair",

        (Language::TraditionalChineseTw, "btn_downgrade") => "降級安裝",
        (Language::TraditionalChineseHk, "btn_downgrade") => "降級安裝",
        (Language::SimplifiedChinese, "btn_downgrade") => "降级安装",
        (Language::Japanese, "btn_downgrade") => "ダウングレード",
        (Language::German, "btn_downgrade") => "Downgrade",
        (_, "btn_downgrade") => "Downgrade",

        (Language::TraditionalChineseTw, "btn_uninstall") => "解除安裝",
        (Language::TraditionalChineseHk, "btn_uninstall") => "解除安裝",
        (Language::SimplifiedChinese, "btn_uninstall") => "卸载",
        (Language::Japanese, "btn_uninstall") => "アンインストール",
        (Language::German, "btn_uninstall") => "Deinstallieren",
        (_, "btn_uninstall") => "Uninstall",

        (Language::TraditionalChineseTw, "btn_finish") => "完成",
        (Language::TraditionalChineseHk, "btn_finish") => "完成",
        (Language::SimplifiedChinese, "btn_finish") => "完成",
        (Language::Japanese, "btn_finish") => "完了",
        (Language::German, "btn_finish") => "Fertigstellen",
        (_, "btn_finish") => "Finish",

        (Language::TraditionalChineseTw, "btn_cancel") => "取消",
        (Language::TraditionalChineseHk, "btn_cancel") => "取消",
        (Language::SimplifiedChinese, "btn_cancel") => "取消",
        (Language::Japanese, "btn_cancel") => "キャンセル",
        (Language::German, "btn_cancel") => "Abbrechen",
        (_, "btn_cancel") => "Cancel",

        (Language::TraditionalChineseTw, "status_ready") => "準備就緒，點擊「立即安裝」開始。",
        (Language::TraditionalChineseHk, "status_ready") => "準備就緒，點擊「立即安裝」開始。",
        (Language::SimplifiedChinese, "status_ready") => "准备就绪，点击“立即安装”开始。",
        (Language::Japanese, "status_ready") => "準備完了。「今すぐインストール」をクリックして開始します。",
        (Language::German, "status_ready") => "Bereit. Klicken Sie auf „Installieren“, um zu beginnen.",
        (_, "status_ready") => "Ready. Click Install to begin.",

        (Language::TraditionalChineseTw, "existing_title") => "偵測到已安裝的 SuperCopy",
        (Language::TraditionalChineseHk, "existing_title") => "偵測到已安裝的 SuperCopy",
        (Language::SimplifiedChinese, "existing_title") => "检测到已安装的 SuperCopy",
        (Language::Japanese, "existing_title") => "既存の SuperCopy を検出しました",
        (Language::German, "existing_title") => "Vorhandene SuperCopy-Installation erkannt",
        (_, "existing_title") => "Existing SuperCopy Installation Detected",

        (Language::TraditionalChineseTw, "done_summary") => "已成功安裝至：",
        (Language::TraditionalChineseHk, "done_summary") => "已成功安裝至：",
        (Language::SimplifiedChinese, "done_summary") => "已成功安装至：",
        (Language::Japanese, "done_summary") => "インストール先：",
        (Language::German, "done_summary") => "Erfolgreich installiert in:",
        (_, "done_summary") => "Successfully installed to:",

        _ => "",
    }
}

const PAYLOAD_EXE: &[u8] = include_bytes!(env!("SUPERCOPY_PAYLOAD_PATH"));
/// Small standalone uninstaller embedded at build time (`dist\SuperCopyUninstall.exe`).
///
/// Empty only when the file was missing during `cargo check`; the installer then falls back to
/// copying itself (the historical 4 MB behaviour).
const UNINSTALLER_EXE: &[u8] = include_bytes!(env!("SUPERCOPY_UNINSTALLER_PATH"));
const SHELL_DLL: &[u8] = include_bytes!(env!("SUPERCOPY_SHELL_PATH"));
// A native ARM64 Explorer cannot load an x64 DLL, even if this installer runs under emulation.
fn has_shell_payload() -> bool {
    if SHELL_DLL.is_empty() {
        return false;
    }
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| unsafe {
        use windows::Win32::Foundation::{BOOL, HANDLE};
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let Ok(kernel) = GetModuleHandleW(windows::core::w!("kernel32.dll")) else { return false };
        let Some(probe) = GetProcAddress(kernel, windows::core::s!("IsWow64Process2")) else {
            return true; // Older x64 Windows does not have ARM64 x64 emulation.
        };
        let probe: unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> BOOL =
            std::mem::transmute(probe);
        let (mut process, mut native) = (0, 0);
        probe(GetCurrentProcess(), &mut process, &mut native).as_bool() && native == 0x8664
    })
}

const APP_VERSION: &str = env!("SUPERCOPY_VERSION");
const BUILD_DATE: &str = match option_env!("SUPERCOPY_BUILD_DATE") {
    Some(d) => d,
    None => "2026-01-01",
};

const ID_LBL_TITLE: i32 = 3020;
const ID_LBL_SUB: i32 = 3021;
const ID_LBL_DIR: i32 = 3022;
const ID_PATH_EDIT: i32 = 3001;
const ID_BTN_BROWSE: i32 = 3002;
const ID_CHK_DESKTOP: i32 = 3003;
const ID_CHK_STARTMENU: i32 = 3004;
const ID_CHK_EXPLORER: i32 = 3005;
const ID_CHK_SHELL: i32 = 3007;
const ID_CHK_AUTOSTART: i32 = 3008;
const ID_CHK_LAUNCH: i32 = 3006;
const ID_BTN_INSTALL: i32 = 3010;
const ID_BTN_CANCEL: i32 = 3011;
const ID_STATUS_LBL: i32 = 3012;

const CLIENT_W_DIP: i32 = 580;
const CLIENT_H_DIP: i32 = 438;

struct SetupState {
    hwnd: HWND,
    dpi: u32,
    font: HFONT,
    bold_font: HFONT,
    title_font: HFONT,
    canvas_brush: HBRUSH,
    card_brush: HBRUSH,
    edit_brush: HBRUSH,
    lbl_title: HWND,
    lbl_sub: HWND,
    lbl_dir: HWND,
    path_edit: HWND,
    btn_browse: HWND,
    chk_desktop: HWND,
    chk_startmenu: HWND,
    chk_explorer: HWND,
    chk_shell: HWND,
    chk_autostart: HWND,
    chk_launch: HWND,
    status_lbl: HWND,
    btn_install: HWND,
    btn_cancel: HWND,
    opt_desktop: bool,
    opt_startmenu: bool,
    opt_explorer: bool,
    opt_shell: bool,
    opt_autostart: bool,
    opt_launch: bool,
    installed_ok: bool,
    installed_exe: Option<PathBuf>,
    lang: Language,
    install_btn_label: String,
}

fn query_system_dpi() -> u32 {
    unsafe {
        let dc = GetDC(HWND::default());
        if !dc.is_invalid() {
            let dpi = GetDeviceCaps(dc, LOGPIXELSX);
            ReleaseDC(HWND::default(), dc);
            if dpi >= 72 {
                return dpi as u32;
            }
        }
    }
    96
}

fn query_window_dpi(hwnd: HWND) -> u32 {
    unsafe {
        if let Ok(user32) = LoadLibraryW(w!("user32.dll")) {
            if let Some(proc) = GetProcAddress(user32, s!("GetDpiForWindow")) {
                let f: unsafe extern "system" fn(HWND) -> u32 = std::mem::transmute(proc);
                let dpi = f(hwnd);
                if dpi >= 72 {
                    return dpi;
                }
            }
        }
    }
    query_system_dpi()
}

fn scale(dip: i32, dpi: u32) -> i32 {
    (((dip as i64 * dpi as i64) + 48) / 96) as i32
}

fn default_install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("Programs").join("SuperCopy")
    } else {
        PathBuf::from(r"C:\Program Files\SuperCopy")
    }
}

fn create_shortcut(target_exe: &Path, shortcut_path: &Path, desc: &str) -> Result<(), String> {
    if let Some(parent) = shortcut_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> Result<(), String> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance ShellLink failed: {e}"))?;
            let target_w = to_wide(&target_exe.to_string_lossy());
            link.SetPath(PCWSTR::from_raw(target_w.as_ptr()))
                .map_err(|e| format!("SetPath failed: {e}"))?;
            if let Some(dir) = target_exe.parent() {
                let dir_w = to_wide(&dir.to_string_lossy());
                let _ = link.SetWorkingDirectory(PCWSTR::from_raw(dir_w.as_ptr()));
            }
            let desc_w = to_wide(desc);
            let _ = link.SetDescription(PCWSTR::from_raw(desc_w.as_ptr()));
            let _ = link.SetIconLocation(PCWSTR::from_raw(target_w.as_ptr()), 0);
            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("IPersistFile cast failed: {e}"))?;
            let lnk_w = to_wide(&shortcut_path.to_string_lossy());
            persist
                .Save(PCWSTR::from_raw(lnk_w.as_ptr()), true)
                .map_err(|e| format!("Save shortcut failed: {e}"))?;
            Ok(())
        })();
        CoUninitialize();
        res
    }
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) {
    let name_w = to_wide(name);
    let val_w = to_wide(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2)
    };
    unsafe {
        let _ = RegSetValueExW(
            hkey,
            PCWSTR::from_raw(name_w.as_ptr()),
            0,
            REG_SZ,
            Some(bytes),
        );
    }
}

fn reg_set_dword(hkey: HKEY, name: &str, value: u32) {
    let name_w = to_wide(name);
    let bytes = value.to_le_bytes();
    unsafe {
        let _ = RegSetValueExW(
            hkey,
            PCWSTR::from_raw(name_w.as_ptr()),
            0,
            REG_DWORD,
            Some(&bytes),
        );
    }
}

fn register_uninstall_entry(
    install_dir: &Path,
    exe_path: &Path,
    uninstaller_path: &Path,
    size_kb: u32,
) {
    let subkey_w = to_wide(supercopy::platform::uninstall::UNINSTALL_REG_SUBKEY);
    let mut hkey = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(subkey_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_ok()
        {
            reg_set_sz(hkey, "DisplayName", "SuperCopy");
            reg_set_sz(hkey, "DisplayVersion", APP_VERSION);
            reg_set_sz(hkey, "Publisher", "SuperCopy Authors");
            reg_set_sz(hkey, "InstallLocation", &install_dir.to_string_lossy());
            reg_set_sz(hkey, "DisplayIcon", &format!("{},0", exe_path.to_string_lossy()));
            reg_set_sz(
                hkey,
                "UninstallString",
                &format!("\"{}\" --uninstall", uninstaller_path.to_string_lossy()),
            );
            reg_set_dword(hkey, "EstimatedSize", size_kb);
            reg_set_dword(hkey, "NoModify", 1);
            reg_set_dword(hkey, "NoRepair", 1);
        }
    }
}

/// Removes the installation. The shared work lives in `platform::uninstall` so the small installed
/// `SuperCopyUninstall.exe` and this compatibility path cannot drift apart.
fn run_uninstall(silent: bool) {
    let title_text = "SuperCopy 解除安裝";
    if !silent {
        let confirm_msg =
            to_wide("確定要解除安裝 SuperCopy 嗎？\n(您的設定檔與站點資料會保留在 %APPDATA%)");
        let title = to_wide(title_text);
        let ans = unsafe {
            MessageBoxW(
                HWND::default(),
                PCWSTR::from_raw(confirm_msg.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                MB_YESNO,
            )
        };
        if ans != IDYES {
            return;
        }
    }

    let report = supercopy::platform::uninstall::perform_registered_from_setup();

    if silent {
        if report.succeeded() {
            println!("SuperCopy uninstalled.");
        } else {
            println!("SuperCopy uninstalled with {} problem(s):", report.errors.len());
            for error in &report.errors {
                println!("  {error}");
            }
        }
        return;
    }

    let done_text = if report.succeeded() {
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
    let done_msg = to_wide(&done_text);
    let title = to_wide(title_text);
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR::from_raw(done_msg.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

enum InstallError {
    /// A genuinely protected location (`Program Files`, `Windows`, `ProgramData`): UAC can fix it.
    ProtectedLocation(supercopy::platform::setup_support::InstallFailure),
    /// A user-writable location refused the write: an ACL problem, never an elevation problem.
    UserLocationDenied(supercopy::platform::setup_support::InstallFailure),
    /// The directory is locked, queued for deletion, or held open by another process.
    TransientLock(supercopy::platform::setup_support::InstallFailure),
    /// The process runs at low integrity (a sandbox or launcher labelled its folder), so the user
    /// profile is unwritable regardless of its ACL.
    LowIntegrity { path: PathBuf, code: u32 },
    /// Anything else, already rendered for the log.
    Other(String),
}

impl InstallError {
    fn from_failure(failure: supercopy::platform::setup_support::InstallFailure) -> Self {
        use supercopy::platform::setup_support::InstallFailure as Failure;
        match &failure {
            Failure::ProtectedLocation { .. } => Self::ProtectedLocation(failure),
            Failure::UserLocationDenied { .. } => Self::UserLocationDenied(failure),
            Failure::TransientLock { .. } => Self::TransientLock(failure),
            Failure::Other { .. } => Self::Other(failure.summary()),
        }
    }

    /// One technical line for `%TEMP%\SuperCopySetup.log`.
    fn log_line(&self) -> String {
        match self {
            Self::ProtectedLocation(failure)
            | Self::UserLocationDenied(failure)
            | Self::TransientLock(failure) => failure.summary(),
            Self::LowIntegrity { path, code } => {
                format!("low_integrity path=\"{}\" win32={code}", path.display())
            }
            Self::Other(message) => format!("other message=\"{message}\""),
        }
    }
}

/// Ensures the install directory exists and is writable, classifying the failure precisely.
///
/// The writability probe runs **before** `create_dir_all` when the directory already exists, so a
/// locked or pending-delete directory on one machine is never misreported as "needs administrator".
fn ensure_install_dir(dir: &Path, log: &mut String) -> Result<(), InstallError> {
    use supercopy::platform::setup_support::{self, DirState};

    let integrity = supercopy::platform::security::process_integrity_rid();
    let _ = writeln!(
        log,
        "integrity={}",
        integrity
            .map(supercopy::platform::security::integrity_label_name)
            .unwrap_or("unknown")
    );

    // A low-integrity process cannot write the user profile even when the ACL grants it: the
    // folder it was launched from is labelled, not its permissions. Say so instead of reporting
    // a bare "access denied".
    if supercopy::platform::security::is_process_low_integrity() {
        if !matches!(setup_support::dir_state(dir), DirState::Writable) {
            let _ = writeln!(log, "low_integrity_target={}", dir.display());
            return Err(InstallError::LowIntegrity {
                path: dir.to_path_buf(),
                code: 5,
            });
        }
    }

    let _ = writeln!(log, "protected_path={}", setup_support::is_protected_path(dir));
    if dir.exists() {
        match setup_support::dir_state(dir) {
            DirState::Writable => {
                let _ = writeln!(log, "dir_state=writable");
                return Ok(());
            }
            DirState::Denied { code } | DirState::Inaccessible { code } => {
                let _ = writeln!(log, "dir_state=unusable code={code}");
                let error = std::io::Error::from_raw_os_error(code as i32);
                return Err(InstallError::from_failure(
                    setup_support::classify_dir_failure(&error, dir, dir),
                ));
            }
            DirState::Missing => {}
        }
    }

    let mut last_error: Option<std::io::Error> = None;
    for attempt in 0..3 {
        match std::fs::create_dir_all(dir) {
            Ok(()) => {
                last_error = None;
                break;
            }
            Err(error) => {
                let _ = writeln!(
                    log,
                    "create_dir_all attempt={attempt} error={error} raw={:?}",
                    error.raw_os_error()
                );
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    if let Some(error) = last_error {
        return Err(InstallError::from_failure(
            setup_support::classify_dir_failure(&error, dir, dir),
        ));
    }

    match setup_support::dir_state(dir) {
        DirState::Writable => {
            let _ = writeln!(log, "dir_state=writable_after_create");
            Ok(())
        }
        DirState::Missing => Err(InstallError::Other(format!(
            "建立後仍找不到安裝資料夾: {}",
            dir.display()
        ))),
        DirState::Denied { code } | DirState::Inaccessible { code } => {
            let error = std::io::Error::from_raw_os_error(code as i32);
            Err(InstallError::from_failure(
                setup_support::classify_dir_failure(&error, dir, dir),
            ))
        }
    }
}

/// Best-effort ownership normalisation after an elevated install.
///
/// An elevated install leaves `%LOCALAPPDATA%\Programs\SuperCopy` owned by `Administrators`. The
/// inherited DACL still lets the user write, but a later ACL change (repair tool, security
/// software) can then turn into an access denial for a standard-user install. Making the
/// installing user the owner removes that machine-local trap.
fn normalize_install_dir_owner(install_dir: &Path, log: &mut String) {
    let user = std::env::var("USERNAME").unwrap_or_default();
    if user.is_empty() {
        return;
    }
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let account = if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    };
    match std::process::Command::new("icacls")
        .arg(install_dir)
        .args(["/setowner", &account, "/C"])
        .status()
    {
        Ok(status) if status.success() => {
            let _ = writeln!(log, "owner_normalized={account}");
        }
        Ok(status) => {
            let _ = writeln!(log, "owner_normalize_exit={:?}", status.code());
        }
        Err(error) => {
            let _ = writeln!(log, "owner_normalize_failed={error}");
        }
    }
}

/// Writes `bytes` to `target_exe` using a staging `.tmp` file + rename-before-replace + retry
/// backoff so transient AV scans, `STATUS_DELETE_PENDING`, or a running tray instance do not
/// falsely fail as a folder permission error.
fn safe_write_exe(target_exe: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = target_exe.parent().unwrap_or(Path::new("."));
    let name = target_exe.file_name().and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid payload name"))?;
    let tmp = parent.join(format!("{name}.tmp.{}", std::process::id()));
    let old = parent.join(format!("{name}.old"));
    let _ = std::fs::remove_file(&old);

    std::fs::write(&tmp, bytes)?;

    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..6 {
        if target_exe.exists() {
            if let Ok(meta) = std::fs::metadata(target_exe) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(target_exe, perms);
                }
            }
            // Windows allows renaming a running `.exe` even when direct overwrite returns os error 5.
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(target_exe, &old);
        }
        match std::fs::rename(&tmp, target_exe) {
            Ok(()) => {
                let _ = std::fs::remove_file(&old);
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "rename failed")))
}

fn perform_install(
    install_dir: &Path,
    make_desktop: bool,
    make_start_menu: bool,
    install_explorer: bool,
    install_shell: bool,
    register_uninstall: bool,
    launch_after: bool,
    owner: HWND,
) -> Result<PathBuf, InstallError> {
    let mut log = String::new();
    let _ = writeln!(
        log,
        "install_dir=\"{}\" version={} elevated={}",
        install_dir.display(),
        APP_VERSION,
        supercopy::platform::security::is_process_elevated()
    );
    let result = perform_install_logged(
        install_dir,
        make_desktop,
        make_start_menu,
        install_explorer,
        install_shell,
        register_uninstall,
        launch_after,
        owner,
        &mut log,
    );
    if let Err(error) = &result {
        let _ = writeln!(log, "result=failed {}", error.log_line());
    }
    let _ = supercopy::platform::diagnostics::append_log("SuperCopySetup", &log);
    result
}

fn perform_install_logged(
    install_dir: &Path,
    make_desktop: bool,
    make_start_menu: bool,
    install_explorer: bool,
    install_shell: bool,
    register_uninstall: bool,
    launch_after: bool,
    owner: HWND,
    log: &mut String,
) -> Result<PathBuf, InstallError> {
    ensure_install_dir(install_dir, log)?;

    let target_exe = install_dir.join("SuperCopy.exe");
    if !PAYLOAD_EXE.is_empty() {
        safe_write_exe(&target_exe, PAYLOAD_EXE).map_err(|e| {
            InstallError::Other(format!(
                "安裝資料夾可寫入，但無法覆寫 SuperCopy.exe（可能正被背景行程、檔案總管或防毒軟體短暫鎖定，請關閉執行中的 SuperCopy 後重試）: {}",
                e
            ))
        })?;
        let _ = writeln!(log, "copied_payload bytes={}", PAYLOAD_EXE.len());
    } else if let Ok(cur) = std::env::current_exe() {
        let sibling = cur.parent().unwrap_or(Path::new(".")).join("SuperCopy.exe");
        if sibling.is_file() {
            let bytes = std::fs::read(&sibling).map_err(|e| {
                InstallError::Other(format!("無法讀取 SuperCopy.exe: {}", e))
            })?;
            safe_write_exe(&target_exe, &bytes).map_err(|e| {
                InstallError::Other(format!("無法複製 SuperCopy.exe: {}", e))
            })?;
        } else {
            return Err(InstallError::Other(
                "安裝程式未內嵌 SuperCopy.exe，請透過 build.ps1 重新建置。".to_string(),
            ));
        }
    }

    let uninstaller = install_dir.join("SuperCopyUninstall.exe");
    if !UNINSTALLER_EXE.is_empty() {
        // Write the small embedded uninstaller instead of copying the whole 4 MB installer.
        let _ = std::fs::remove_file(&uninstaller);
        match std::fs::write(&uninstaller, UNINSTALLER_EXE) {
            Ok(()) => {
                let _ = writeln!(
                    log,
                    "uninstaller=embedded bytes={} \"{}\"",
                    UNINSTALLER_EXE.len(),
                    uninstaller.display()
                );
            }
            Err(error) => {
                let _ = writeln!(log, "uninstaller=embedded_failed error={error}");
                if let Ok(cur) = std::env::current_exe() {
                    if cur != uninstaller {
                        let _ = std::fs::copy(&cur, &uninstaller);
                    }
                }
            }
        }
    } else if let Ok(cur) = std::env::current_exe() {
        // Fallback for a build where dist\SuperCopyUninstall.exe was missing.
        if cur != uninstaller {
            let _ = std::fs::copy(&cur, &uninstaller);
            let _ = writeln!(log, "uninstaller=copy_of_installer");
        }
    }

    let size_kb = (std::fs::metadata(&target_exe)
        .map(|m| m.len())
        .unwrap_or(0)
        / 1024) as u32;
    if register_uninstall {
        register_uninstall_entry(install_dir, &target_exe, &uninstaller, size_kb.max(1024));
    } else {
        let _ = writeln!(log, "uninstall_entry=skipped");
    }

    // Clean up any stale/duplicate SuperCopy*.lnk shortcuts across Per-User, OneDrive,
    // and All-Users Desktop/Start Menu before creating the single canonical shortcut.
    let cleaned_shortcuts = supercopy::platform::uninstall::cleanup_duplicate_shortcuts();
    let _ = writeln!(log, "duplicate_shortcuts_cleaned={cleaned_shortcuts}");

    if make_desktop {
        match supercopy::platform::uninstall::desktop_shortcut_path() {
            Some(lnk) => match create_shortcut(
                &target_exe,
                &lnk,
                "SuperCopy — High-Performance File Copy Tool",
            ) {
                Ok(()) => {
                    let _ = writeln!(log, "desktop_shortcut=created \"{}\"", lnk.display());
                }
                Err(error) => {
                    let _ = writeln!(log, "desktop_shortcut=failed \"{}\" error={error}", lnk.display());
                }
            },
            None => {
                let _ = writeln!(log, "desktop_shortcut=skipped (USERPROFILE missing)");
            }
        }
    }
    if make_start_menu {
        match supercopy::platform::uninstall::start_menu_shortcut_path() {
            Some(lnk) => match create_shortcut(
                &target_exe,
                &lnk,
                "SuperCopy — High-Performance File Copy Tool",
            ) {
                Ok(()) => {
                    let _ = writeln!(log, "start_menu_shortcut=created \"{}\"", lnk.display());
                }
                Err(error) => {
                    let _ = writeln!(
                        log,
                        "start_menu_shortcut=failed \"{}\" error={error}",
                        lnk.display()
                    );
                }
            },
            None => {
                let _ = writeln!(log, "start_menu_shortcut=skipped (APPDATA missing)");
            }
        }
    }
    if install_explorer {
        // Register Explorer context menu pointing to the installed SuperCopy.exe (HKCU, no admin required).
        let _ = ShellIntegration::install_for_executable(&target_exe.to_string_lossy());
    }
    if install_shell && has_shell_payload() {
        let dll = install_dir.join(supercopy::platform::shell::DRAG_DROP_DLL);
        safe_write_exe(&dll, SHELL_DLL).map_err(|error| {
            InstallError::Other(format!("SuperCopyShell.dll: {error}"))
        })?;
        supercopy::platform::shell::register_drag_drop(&dll).map_err(InstallError::Other)?;
        let _ = writeln!(log, "explorer_right_drag=installed");
    } else if has_shell_payload() {
        supercopy::platform::uninstall::unregister_owned_drag_drop(install_dir)
            .map_err(InstallError::Other)?;
    }

    // When this install ran elevated, grant the machine-wide port range once. Later standard-user
    // launches (and portable copies at any path) then never need another UAC prompt.
    if supercopy::platform::security::is_process_elevated() {
        match supercopy::net_transfer::firewall::add_port_range_rules(
            supercopy::net_transfer::discovery::DEFAULT_LAN_PORT,
        ) {
            Ok(()) => {
                let _ = writeln!(log, "firewall_port_rules=applied");
            }
            Err(error) => {
                let _ = writeln!(log, "firewall_port_rules=failed error={error}");
            }
        }
        normalize_install_dir_owner(install_dir, log);
    }

    if launch_after {
        let verb = to_wide("open");
        let exe_w = to_wide(&target_exe.to_string_lossy());
        // First launch after setup: show the quick tour (ignored once it has been completed).
        let args_w = to_wide("--show-tour");
        unsafe {
            let _ = ShellExecuteW(
                owner,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(exe_w.as_ptr()),
                PCWSTR::from_raw(args_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    let _ = writeln!(log, "result=installed target=\"{}\"", target_exe.display());
    Ok(target_exe)
}

unsafe fn get_edit_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let n = GetWindowTextW(hwnd, &mut buf);
    buf.truncate(n as usize);
    String::from_utf16_lossy(&buf)
}

unsafe fn create_font(dpi: u32, pt: i32, bold: bool) -> HFONT {
    let h = -((pt * dpi as i32) / 72);
    let face = to_wide(supercopy::ui::theme::resolve_installed_ui_font());
    CreateFontW(
        h,
        0,
        0,
        0,
        if bold {
            FW_SEMIBOLD.0 as i32
        } else {
            FW_NORMAL.0 as i32
        },
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR::from_raw(face.as_ptr()),
    )
}

unsafe fn draw_fluent_checkbox(
    dc: HDC,
    rc: &RECT,
    label: &str,
    checked: bool,
    dpi: u32,
    font: HFONT,
    card_brush: HBRUSH,
) {
    let d2d_ok = supercopy::ui::dark_controls::with_d2d_dc(dc, rc, |rt, wf| {
        let w = (rc.right - rc.left).max(1) as f32;
        let h = (rc.bottom - rc.top).max(1) as f32;
        let bg = supercopy::ui::dark_controls::d2d_color_from_colorref(COLORREF(0x002B_2B2B));
        rt.Clear(Some(&bg));
        let sz = scale(18, dpi).max(14) as f32;
        let bx_f = scale(2, dpi) as f32;
        let by_f = (h - sz) * 0.5;
        let box_rc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: bx_f,
            top: by_f,
            right: bx_f + sz,
            bottom: by_f + sz,
        };
        if checked {
            supercopy::ui::dark_controls::d2d_fill_rounded_rect(
                rt,
                box_rc,
                4.0,
                COLORREF(0x00FF_C24C),
                Some((COLORREF(0x00FF_C24C), 1.0)),
            );
            let ck_c = supercopy::ui::dark_controls::d2d_color_from_colorref(COLORREF(0x0010_1010));
            if let Ok(br) = rt.CreateSolidColorBrush(&ck_c, None) {
                let p1 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: bx_f + sz * 0.24,
                    y: by_f + sz * 0.52,
                };
                let p2 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: bx_f + sz * 0.44,
                    y: by_f + sz * 0.72,
                };
                let p3 = windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                    x: bx_f + sz * 0.78,
                    y: by_f + sz * 0.30,
                };
                rt.DrawLine(p1, p2, &br, (scale(2, dpi).max(2)) as f32, None);
                rt.DrawLine(p2, p3, &br, (scale(2, dpi).max(2)) as f32, None);
            }
        } else {
            supercopy::ui::dark_controls::d2d_fill_rounded_rect(
                rt,
                box_rc,
                4.0,
                COLORREF(0x0022_2222),
                Some((COLORREF(0x008A_8A8A), 1.0)),
            );
        }
        let trc = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: bx_f + sz + scale(10, dpi) as f32,
            top: 0.0,
            right: w,
            bottom: h,
        };
        supercopy::ui::dark_controls::d2d_draw_text_with_font(
            rt,
            wf,
            label,
            trc,
            font,
            scale(14, dpi).max(12) as f32,
            false,
            false,
            COLORREF(0x00F3_F3F3),
        );
    });
    if d2d_ok {
        return;
    }

    FillRect(dc, rc, card_brush);

    let box_sz = scale(18, dpi).max(14);
    let bx = rc.left + scale(2, dpi);
    let by = rc.top + ((rc.bottom - rc.top) - box_sz) / 2;
    let rad = scale(4, dpi).max(3);

    if checked {
        let br = CreateSolidBrush(COLORREF(0x00FF_C24C)); // #4CC2FF Fluent accent blue (BGR)
        let pen = CreatePen(PS_SOLID, scale(1, dpi).max(1), COLORREF(0x00FF_C24C));
        let old_br = SelectObject(dc, HGDIOBJ(br.0));
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, bx, by, bx + box_sz, by + box_sz, rad, rad);
        SelectObject(dc, old_br);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(br.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));

        // Crisp dark checkmark inside accent box
        let ck_pen = CreatePen(PS_SOLID, scale(2, dpi).max(2), COLORREF(0x0010_1010));
        let old_ck = SelectObject(dc, HGDIOBJ(ck_pen.0));
        let x1 = bx + box_sz * 24 / 100;
        let y1 = by + box_sz * 52 / 100;
        let x2 = bx + box_sz * 44 / 100;
        let y2 = by + box_sz * 72 / 100;
        let x3 = bx + box_sz * 78 / 100;
        let y3 = by + box_sz * 30 / 100;
        let _ = MoveToEx(dc, x1, y1, None);
        let _ = LineTo(dc, x2, y2);
        let _ = LineTo(dc, x3, y3);
        SelectObject(dc, old_ck);
        let _ = DeleteObject(HGDIOBJ(ck_pen.0));
    } else {
        let br = CreateSolidBrush(COLORREF(0x0022_2222));
        let pen = CreatePen(PS_SOLID, scale(1, dpi).max(1), COLORREF(0x008A_8A8A));
        let old_br = SelectObject(dc, HGDIOBJ(br.0));
        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, bx, by, bx + box_sz, by + box_sz, rad, rad);
        SelectObject(dc, old_br);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(HGDIOBJ(br.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }

    let old_font = SelectObject(dc, HGDIOBJ(font.0));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00F3_F3F3));
    let mut text_rc = RECT {
        left: bx + box_sz + scale(10, dpi),
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    let mut wide = to_wide(label);
    if wide.last() == Some(&0) {
        wide.pop();
    }
    let _ = DrawTextW(
        dc,
        &mut wide,
        &mut text_rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(dc, old_font);
}

unsafe fn rebuild_fonts(st: &mut SetupState) {
    if !st.font.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(st.font.0));
    }
    if !st.bold_font.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(st.bold_font.0));
    }
    if !st.title_font.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(st.title_font.0));
    }
    st.font = create_font(st.dpi, 10, false);
    st.bold_font = create_font(st.dpi, 10, true);
    st.title_font = create_font(st.dpi, 15, true);
}

unsafe fn relayout_controls(st: &SetupState) {
    let dpi = st.dpi;
    let px = |d: i32| scale(d, dpi);

    let place = |ctrl: HWND, x: i32, y: i32, w: i32, h: i32, font: HFONT| {
        if !ctrl.is_invalid() {
            let _ = MoveWindow(ctrl, px(x), px(y), px(w), px(h), true);
            let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    };

    place(st.lbl_title, 24, 18, 532, 30, st.title_font);
    place(st.lbl_sub, 24, 50, 532, 22, st.font);

    place(st.lbl_dir, 36, 98, 508, 22, st.bold_font);
    place(st.path_edit, 36, 124, 412, 30, st.font);
    place(st.btn_browse, 456, 124, 88, 30, st.font);

    place(st.chk_desktop, 36, 170, 508, 26, st.font);
    place(st.chk_startmenu, 36, 200, 508, 26, st.font);
    place(st.chk_explorer, 36, 230, 508, 26, st.font);
    place(st.chk_shell, 36, 258, 508, 26, st.font);
    let autostart_y = if has_shell_payload() { 286 } else { 260 };
    place(st.chk_autostart, 36, autostart_y, 508, 26, st.font);
    place(st.chk_launch, 36, autostart_y + 28, 508, 26, st.font);

    place(st.status_lbl, 24, 354, 316, 56, st.font);
    place(st.btn_install, 352, 364, 112, 38, st.bold_font);
    place(st.btn_cancel, 472, 364, 84, 38, st.font);

    let _ = InvalidateRect(st.hwnd, None, BOOL(1));
}

unsafe extern "system" fn setup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    supercopy::ui::ffi_safety::ffi_guard("setup::setup_wnd_proc", LRESULT(0), || {
        setup_wnd_proc_inner(hwnd, msg, wparam, lparam)
    })
}

unsafe fn setup_wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            supercopy::ui::ffi_safety::set_window_long_ptr(
                hwnd,
                GWLP_USERDATA,
                cs.lpCreateParams as isize,
            );
            // Windows 11 Dark Title Bar + Rounded Corners
            let dark: BOOL = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(20),
                &dark as *const _ as *const c_void,
                std::mem::size_of::<BOOL>() as u32,
            );
            let pref: u32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(33),
                &pref as *const _ as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if !ptr.is_null() {
                let st = &mut *ptr;
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi >= 72 {
                    st.dpi = new_dpi;
                    rebuild_fonts(st);
                    let suggested = &*(lparam.0 as *const RECT);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    relayout_controls(st);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if !ptr.is_null() {
                let st = &*ptr;
                let dc = HDC(wparam.0 as *mut c_void);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(dc, &rc, st.canvas_brush);

                let px = |d: i32| scale(d, st.dpi);
                let pen = CreatePen(PS_SOLID, px(1).max(1), COLORREF(0x003D_3D3D));
                let old_br = SelectObject(dc, HGDIOBJ(st.card_brush.0));
                let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(
                    dc,
                    px(20),
                    px(84),
                    rc.right - px(20),
                    px(if has_shell_payload() { 346 } else { 324 }),
                    px(10),
                    px(10),
                );
                SelectObject(dc, old_br);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));

                // Draw large green Fluent checkmark badge on the Install Finished screen.
                if st.installed_ok {
                    let cx = (rc.left + rc.right) / 2;
                    let cy = px(152);
                    let r = px(32);
                    let ok_br = CreateSolidBrush(COLORREF(0x005F_CB6C)); // #6CCB5F
                    let ok_pen = CreatePen(PS_SOLID, px(1).max(1), COLORREF(0x005F_CB6C));
                    let ob = SelectObject(dc, HGDIOBJ(ok_br.0));
                    let op = SelectObject(dc, HGDIOBJ(ok_pen.0));
                    let _ = windows::Win32::Graphics::Gdi::Ellipse(
                        dc,
                        cx - r,
                        cy - r,
                        cx + r,
                        cy + r,
                    );
                    SelectObject(dc, ob);
                    SelectObject(dc, op);
                    let _ = DeleteObject(HGDIOBJ(ok_br.0));
                    let _ = DeleteObject(HGDIOBJ(ok_pen.0));

                    let chk_pen = CreatePen(PS_SOLID, px(4).max(2), COLORREF(0x0014_1414));
                    let cp = SelectObject(dc, HGDIOBJ(chk_pen.0));
                    let _ = MoveToEx(dc, cx - px(12), cy + px(1), None);
                    let _ = LineTo(dc, cx - px(3), cy + px(10));
                    let _ = LineTo(dc, cx + px(14), cy - px(9));
                    SelectObject(dc, cp);
                    let _ = DeleteObject(HGDIOBJ(chk_pen.0));
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if !ptr.is_null() {
                let st = &*ptr;
                let dc = HDC(wparam.0 as *mut c_void);
                let ctl = HWND(lparam.0 as *mut c_void);
                SetBkMode(dc, TRANSPARENT);
                let id = GetDlgCtrlID(ctl);
                if id == ID_LBL_SUB {
                    SetTextColor(dc, COLORREF(0x00B8_B8B8));
                    SetBkColor(dc, COLORREF(0x0020_2020));
                    return LRESULT(st.canvas_brush.0 as isize);
                }
                SetTextColor(dc, COLORREF(0x00F3_F3F3));
                if id == ID_LBL_DIR
                    || id == ID_CHK_DESKTOP
                    || id == ID_CHK_STARTMENU
                    || id == ID_CHK_SHELL
                    || id == ID_CHK_EXPLORER
                    || id == ID_CHK_AUTOSTART
                    || id == ID_CHK_LAUNCH
                {
                    SetBkColor(dc, COLORREF(0x002B_2B2B));
                    return LRESULT(st.card_brush.0 as isize);
                }
                SetBkColor(dc, COLORREF(0x0020_2020));
                return LRESULT(st.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if !ptr.is_null() {
                let st = &*ptr;
                let dc = HDC(wparam.0 as *mut c_void);
                SetBkColor(dc, COLORREF(0x001A_1A1A));
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                return LRESULT(st.edit_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if !ptr.is_null() {
                let st = &*ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                let pressed = (dis.itemState.0 & 0x0001) != 0;
                let disabled = (dis.itemState.0 & 0x0004) != 0;
                match dis.CtlID as i32 {
                    ID_CHK_DESKTOP => {
                        draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "opt_desktop"),
                            st.opt_desktop,
                            st.dpi,
                            st.font,
                            st.card_brush,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_STARTMENU => {
                        draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "opt_startmenu"),
                            st.opt_startmenu,
                            st.dpi,
                            st.font,
                            st.card_brush,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_SHELL => {
                        draw_fluent_checkbox(dis.hDC, &dis.rcItem, supercopy::ui::i18n::t("settings.shell.install_dll"), st.opt_shell, st.dpi, st.font, st.card_brush);
                        return LRESULT(1);
                    }
                    ID_CHK_EXPLORER => {
                        draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "opt_explorer"),
                            st.opt_explorer,
                            st.dpi,
                            st.font,
                            st.card_brush,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_AUTOSTART => {
                        draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "opt_autostart"),
                            st.opt_autostart,
                            st.dpi,
                            st.font,
                            st.card_brush,
                        );
                        return LRESULT(1);
                    }
                    ID_CHK_LAUNCH => {
                        draw_fluent_checkbox(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "opt_launch"),
                            st.opt_launch,
                            st.dpi,
                            st.font,
                            st.card_brush,
                        );
                        return LRESULT(1);
                    }
                    ID_BTN_INSTALL => {
                        let label = if st.installed_ok {
                            tr(st.lang, "btn_finish")
                        } else {
                            st.install_btn_label.as_str()
                        };
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            label,
                            true,
                            pressed,
                            disabled,
                            true,
                            st.bold_font,
                        );
                        return LRESULT(1);
                    }
                    ID_BTN_CANCEL => {
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "btn_cancel"),
                            false,
                            pressed,
                            disabled,
                            true,
                            st.font,
                        );
                        return LRESULT(1);
                    }
                    ID_BTN_BROWSE => {
                        draw_fluent_button(
                            dis.hDC,
                            &dis.rcItem,
                            tr(st.lang, "browse"),
                            false,
                            pressed,
                            disabled,
                            true,
                            st.font,
                        );
                        return LRESULT(1);
                    }
                    _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let st = &mut *ptr;
            let id = (wparam.0 & 0xFFFF) as i32;
            match id {
                ID_CHK_DESKTOP => {
                    st.opt_desktop = !st.opt_desktop;
                    let _ = InvalidateRect(st.chk_desktop, None, BOOL(1));
                }
                ID_CHK_STARTMENU => {
                    st.opt_startmenu = !st.opt_startmenu;
                    let _ = InvalidateRect(st.chk_startmenu, None, BOOL(1));
                }
                ID_CHK_SHELL => {
                    st.opt_shell = !st.opt_shell;
                    let _ = InvalidateRect(st.chk_shell, None, BOOL(1));
                }
                ID_CHK_EXPLORER => {
                    st.opt_explorer = !st.opt_explorer;
                    let _ = InvalidateRect(st.chk_explorer, None, BOOL(1));
                }
                ID_CHK_AUTOSTART => {
                    st.opt_autostart = !st.opt_autostart;
                    let _ = InvalidateRect(st.chk_autostart, None, BOOL(1));
                }
                ID_CHK_LAUNCH => {
                    st.opt_launch = !st.opt_launch;
                    let _ = InvalidateRect(st.chk_launch, None, BOOL(1));
                }
                ID_BTN_BROWSE => {
                    if let Some(dir) = supercopy::ui::dialogs::browse_for_folder(hwnd) {
                        let w = to_wide(&dir);
                        let _ = SetWindowTextW(st.path_edit, PCWSTR::from_raw(w.as_ptr()));
                    }
                }
                ID_BTN_INSTALL => {
                    if st.installed_ok {
                        if st.opt_launch {
                            if let Some(exe) = &st.installed_exe {
                                let open = to_wide("open");
                                let exe_w = to_wide(&exe.to_string_lossy());
                                let args_w = to_wide("--show-tour");
                                let _ = ShellExecuteW(
                                    hwnd,
                                    PCWSTR::from_raw(open.as_ptr()),
                                    PCWSTR::from_raw(exe_w.as_ptr()),
                                    PCWSTR::from_raw(args_w.as_ptr()),
                                    PCWSTR::null(),
                                    SW_SHOWNORMAL,
                                );
                            }
                        }
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    let dir_str = get_edit_text(st.path_edit);
                    let dir = if dir_str.trim().is_empty() {
                        default_install_dir()
                    } else {
                        PathBuf::from(dir_str.trim())
                    };
                    let log_note = format!(
                        "\n\nLog: {}",
                        supercopy::platform::diagnostics::log_path("SuperCopySetup").display()
                    );
                    match perform_install(
                        &dir,
                        st.opt_desktop,
                        st.opt_startmenu,
                        st.opt_explorer,
                        st.opt_shell,
                        true,
                        false,
                        hwnd,
                    ) {
                        Ok(exe) => {
                            if st.opt_autostart {
                                let _ = supercopy::platform::autostart::sync_for_exe(&exe, true, true);
                                if let Ok(mut s) = supercopy::platform::Settings::load() {
                                    s.start_with_windows = true;
                                    s.start_minimized_to_tray = true;
                                    let _ = s.save();
                                }
                            }
                            st.installed_ok = true;
                            st.installed_exe = Some(exe.clone());
                            // Transition to dedicated Fluent Install Finished screen.
                            let hdr = to_wide(tr(st.lang, "header_done"));
                            let _ = SetWindowTextW(st.lbl_title, PCWSTR::from_raw(hdr.as_ptr()));
                            let msg = format!("{} {}", tr(st.lang, "done_summary"), exe.display());
                            let w = to_wide(&msg);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            for h in [
                                st.lbl_dir,
                                st.path_edit,
                                st.btn_browse,
                                st.chk_desktop,
                                st.chk_startmenu,
                                st.chk_explorer,
                                st.chk_shell,
                                st.chk_autostart,
                                st.btn_cancel,
                            ] {
                                let _ = ShowWindow(h, SW_HIDE);
                            }
                            let px = |d: i32| scale(d, st.dpi);
                            let _ = MoveWindow(st.chk_launch, px(160), px(220), px(340), px(28), true);
                            let _ = MoveWindow(st.status_lbl, px(36), px(258), px(CLIENT_W_DIP - 72), px(38), true);
                            let _ = InvalidateRect(hwnd, None, BOOL(1));
                        }
                        Err(InstallError::ProtectedLocation(failure)) => {
                            let detail = format!(
                                "無法建立安裝資料夾\n{}\n存取被拒 (Win32 {})。",
                                failure.path().display(),
                                failure.code()
                            );
                            let w = to_wide(&detail);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            let ask = to_wide(&format!(
                                "{detail}\n\n所選安裝資料夾需要系統管理員權限。\n是否要以系統管理員身分重新啟動安裝程式？\n（若選擇「否」，可改用預設的個人目錄免管理員安裝）{log_note}"
                            ));
                            let cap = to_wide("需要系統管理員權限");
                            if MessageBoxW(
                                hwnd,
                                PCWSTR::from_raw(ask.as_ptr()),
                                PCWSTR::from_raw(cap.as_ptr()),
                                MB_YESNO,
                            ) == IDYES
                            {
                                if let Ok(cur_exe) = std::env::current_exe() {
                                    let verb = to_wide("runas");
                                    let file = to_wide(&cur_exe.to_string_lossy());
                                    let args = to_wide(&format!(
                                        "--install-dir \"{}\"",
                                        dir.to_string_lossy()
                                    ));
                                    let _ = ShellExecuteW(
                                        hwnd,
                                        PCWSTR::from_raw(verb.as_ptr()),
                                        PCWSTR::from_raw(file.as_ptr()),
                                        PCWSTR::from_raw(args.as_ptr()),
                                        PCWSTR::null(),
                                        SW_SHOWNORMAL,
                                    );
                                    let _ = DestroyWindow(hwnd);
                                }
                            }
                        }
                        Err(InstallError::UserLocationDenied(failure)) => {
                            let detail = format!(
                                "無法建立安裝資料夾\n{}\n存取被拒 (Win32 {})。\n\n\
                                 這個位置位於目前使用者的設定檔，正常不需要系統管理員權限。\n\
                                 可能是資料夾權限被改寫，或路徑被其他程式鎖定，因此不建議再提權。\n\n\
                                 • 改用預設資料夾（%LOCALAPPDATA%\\Programs\\SuperCopy）\n\
                                 • 或關閉執行中的 SuperCopy／檔案總管後重試\n\
                                 • 執行 SuperCopy.exe --self-check 可取得完整診斷{log_note}",
                                failure.path().display(),
                                failure.code()
                            );
                            let w = to_wide(&detail);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            let cap = to_wide("安裝資料夾權限異常");
                            let _ = MessageBoxW(
                                hwnd,
                                PCWSTR::from_raw(w.as_ptr()),
                                PCWSTR::from_raw(cap.as_ptr()),
                                MB_OK | MB_ICONERROR,
                            );
                        }
                        Err(InstallError::TransientLock(failure)) => {
                            let detail = format!(
                                "安裝資料夾目前無法使用\n{}\nWin32 {}（檔案被鎖定或正在刪除）。\n\n\
                                 請關閉執行中的 SuperCopy、開著的檔案總管視窗或防毒掃描後再試一次；\n\
                                 稍候幾秒重試通常就會成功。{log_note}",
                                failure.path().display(),
                                failure.code()
                            );
                            let w = to_wide(&detail);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            let cap = to_wide("安裝資料夾被鎖定");
                            let _ = MessageBoxW(
                                hwnd,
                                PCWSTR::from_raw(w.as_ptr()),
                                PCWSTR::from_raw(cap.as_ptr()),
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                        Err(InstallError::LowIntegrity { path, code }) => {
                            let detail = format!(
                                "無法建立安裝資料夾\n{}\n存取被拒 (Win32 {})。\n\n\
                                 安裝程式目前以「低完整性層級 (Low IL)」執行，\n\
                                 因此無法寫入使用者設定檔（%LOCALAPPDATA% / %APPDATA%）。\n\n\
                                 原因：安裝檔所在的資料夾帶有低完整性標記（常見於沙箱、代理工具\n\
                                 或受保護的工作目錄）。權限本身沒有問題，是執行層級被降級。\n\n\
                                 解法：把 SuperCopySetup.exe 複製到桌面或「下載」資料夾後再執行，\n\
                                 複製後會恢復正常完整性層級。{log_note}",
                                path.display(),
                                code
                            );
                            let w = to_wide(&detail);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            let cap = to_wide("安裝程式以低完整性層級執行");
                            let _ = MessageBoxW(
                                hwnd,
                                PCWSTR::from_raw(w.as_ptr()),
                                PCWSTR::from_raw(cap.as_ptr()),
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                        Err(InstallError::Other(err)) => {
                            let w = to_wide(&err);
                            let _ = SetWindowTextW(st.status_lbl, PCWSTR::from_raw(w.as_ptr()));
                            let cap = to_wide("安裝失敗");
                            let _ = MessageBoxW(
                                hwnd,
                                PCWSTR::from_raw(w.as_ptr()),
                                PCWSTR::from_raw(cap.as_ptr()),
                                MB_OK | MB_ICONERROR,
                            );
                        }
                    }
                }
                ID_BTN_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn invoked_as_uninstaller() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .map(|name| supercopy::platform::setup_support::uninstaller_name_matches(&name))
        .unwrap_or(false)
}

fn main() {
    // Same teardown fault as the main app: release the thread-local D2D control cache before the
    // process exits, otherwise DXGI faults inside the TLS destructor after any owner-drawn paint.
    let _d2d_state_guard = supercopy::ui::dark_controls::ThreadD2dStateGuard;
    supercopy::ui::ffi_safety::install_standalone_panic_hook("setup");
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| {
        a.eq_ignore_ascii_case("--help") || a == "-h" || a == "/?" || a.eq_ignore_ascii_case("/help")
    }) {
        let help = format!(
            "SuperCopy Setup v{APP_VERSION} (Build {BUILD_DATE})\n\
             \n\
             USAGE:\n\
               SuperCopySetup.exe [OPTIONS]\n\
             \n\
             OPTIONS:\n\
               -h, --help, /?          Show this help message\n\
               --install-dir <dir>     Pre-fill installation directory\n\
               --silent                Install without the window (use with --install-dir)\n\
               --no-desktop            With --silent: skip the desktop shortcut\n\
               --no-start-menu         With --silent: skip the Start Menu shortcut\n\
               --no-shell-dll          With --silent: skip the Explorer right-drag extension\n\
               --no-explorer           With --silent: skip both Explorer integrations\n\
               --no-register           With --silent: skip the per-user uninstall entry\n\
               --uninstall             Uninstall SuperCopy from this PC\n"
        );
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() } {
            println!("\n{help}");
        } else {
            let t = to_wide("SuperCopy Setup — Help");
            let b = to_wide(&help);
            unsafe {
                let _ = MessageBoxW(
                    HWND::default(),
                    PCWSTR::from_raw(b.as_ptr()),
                    PCWSTR::from_raw(t.as_ptr()),
                    MB_OK,
                );
            }
        }
        return;
    }

    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("--silent"));
    let no_desktop = args.iter().any(|a| a.eq_ignore_ascii_case("--no-desktop"));
    let no_start_menu = args.iter().any(|a| a.eq_ignore_ascii_case("--no-start-menu"));
    let no_explorer = args.iter().any(|a| a.eq_ignore_ascii_case("--no-explorer"));
    let no_register = args.iter().any(|a| a.eq_ignore_ascii_case("--no-register"));

    // The installed uninstaller is a copy of this executable, so its file name — not an argument —
    // identifies the uninstall intent when the user double-clicks it.
    if args.iter().any(|a| a.eq_ignore_ascii_case("--uninstall")) || invoked_as_uninstaller() {
        run_uninstall(silent);
        return;
    }

    let prefill_dir = args
        .windows(2)
        .find(|w| w[0].eq_ignore_ascii_case("--install-dir"))
        .map(|w| w[1].trim_matches('"').to_string());

    if silent {
        let dir = prefill_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(default_install_dir);
        let log_path = supercopy::platform::diagnostics::log_path("SuperCopySetup");
        match perform_install(
            &dir,
            !no_desktop,
            !no_start_menu,
            !no_explorer,
            !no_explorer && !args.iter().any(|a| a.eq_ignore_ascii_case("--no-shell-dll")),
            !no_register,
            false,
            HWND::default(),
        ) {
            Ok(exe) => {
                println!("installed: {}", exe.display());
                println!("log: {}", log_path.display());
            }
            Err(error) => {
                println!("install failed: {}", error.log_line());
                println!("log: {}", log_path.display());
                std::process::exit(1);
            }
        }
        return;
    }

    unsafe {
        let lang = detect_system_language();
        set_current_language(lang);
        let inst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let dpi = query_system_dpi();

        let def_dir = prefill_dir.unwrap_or_else(|| default_install_dir().to_string_lossy().to_string());
        let install_status = supercopy::platform::setup_support::detect_existing_installation(
            Path::new(&def_dir),
            APP_VERSION,
            &["SuperCopy.exe", "SuperCopyUninstall.exe"],
            None,
        );

        // Existing / newer version detection modal: ask the user what action to take.
        if !matches!(
            install_status,
            supercopy::platform::setup_support::InstallStatus::Fresh
        ) {
            let (prompt_msg, primary_lbl) = match &install_status {
                supercopy::platform::setup_support::InstallStatus::Upgrade { installed_version } => (
                    format!(
                        "Installed: v{installed_version}\nInstaller: v{APP_VERSION}\n\n{}\n({})",
                        tr(lang, "btn_upgrade"),
                        def_dir
                    ),
                    tr(lang, "btn_upgrade"),
                ),
                supercopy::platform::setup_support::InstallStatus::UpToDate { installed_version } => (
                    format!(
                        "Installed: v{installed_version}\nInstaller: v{APP_VERSION}\n\n{}\n({})",
                        tr(lang, "btn_reinstall"),
                        def_dir
                    ),
                    tr(lang, "btn_reinstall"),
                ),
                supercopy::platform::setup_support::InstallStatus::Repair {
                    installed_version,
                    missing_files,
                } => (
                    format!(
                        "Installed: v{installed_version} (missing: {})\nInstaller: v{APP_VERSION}",
                        missing_files.join(", ")
                    ),
                    tr(lang, "btn_repair"),
                ),
                supercopy::platform::setup_support::InstallStatus::Downgrade { installed_version } => (
                    format!(
                        "Installed (newer): v{installed_version}\nInstaller: v{APP_VERSION}\n\n{}",
                        tr(lang, "btn_downgrade")
                    ),
                    tr(lang, "btn_downgrade"),
                ),
                supercopy::platform::setup_support::InstallStatus::Fresh => unreachable!(),
            };
            let spec = supercopy::ui::fluent_dialog::FluentDialogSpec::new(
                tr(lang, "existing_title"),
                prompt_msg,
            )
            .button(tr(lang, "btn_cancel"), false)
            .button(tr(lang, "btn_uninstall"), false)
            .button(primary_lbl, true);
            match supercopy::ui::fluent_dialog::show_fluent_dialog(HWND::default(), &spec, true, dpi) {
                Some(res) if res.button_index == 2 => {
                    // Continue into the main setup window to upgrade/reinstall/repair.
                }
                Some(res) if res.button_index == 1 => {
                    run_uninstall(false);
                    return;
                }
                _ => {
                    return;
                }
            }
        }

        let app_icon = LoadIconW(inst, PCWSTR(1usize as *const u16)).unwrap_or_default();

        let class_name = to_wide("SuperCopySetupClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(setup_wnd_proc),
            hInstance: inst.into(),
            hIcon: app_icon,
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let initial_btn = match &install_status {
            supercopy::platform::setup_support::InstallStatus::Fresh => tr(lang, "btn_install"),
            supercopy::platform::setup_support::InstallStatus::Upgrade { .. } => tr(lang, "btn_upgrade"),
            supercopy::platform::setup_support::InstallStatus::UpToDate { .. } => tr(lang, "btn_reinstall"),
            supercopy::platform::setup_support::InstallStatus::Repair { .. } => tr(lang, "btn_repair"),
            supercopy::platform::setup_support::InstallStatus::Downgrade { .. } => tr(lang, "btn_downgrade"),
        };

        let mut state = Box::new(SetupState {
            hwnd: HWND::default(),
            dpi,
            font: create_font(dpi, 10, false),
            bold_font: create_font(dpi, 10, true),
            title_font: create_font(dpi, 15, true),
            canvas_brush: CreateSolidBrush(COLORREF(0x0020_2020)),
            card_brush: CreateSolidBrush(COLORREF(0x002B_2B2B)),
            edit_brush: CreateSolidBrush(COLORREF(0x001A_1A1A)),
            lbl_title: HWND::default(),
            lbl_sub: HWND::default(),
            lbl_dir: HWND::default(),
            path_edit: HWND::default(),
            btn_browse: HWND::default(),
            chk_desktop: HWND::default(),
            chk_startmenu: HWND::default(),
            chk_explorer: HWND::default(),
            chk_shell: HWND::default(),
            chk_autostart: HWND::default(),
            chk_launch: HWND::default(),
            status_lbl: HWND::default(),
            btn_install: HWND::default(),
            btn_cancel: HWND::default(),
            opt_desktop: true,
            opt_startmenu: true,
            opt_explorer: true,
            opt_shell: has_shell_payload(),
            opt_autostart: false,
            opt_launch: true,
            installed_ok: false,
            installed_exe: None,
            lang,
            install_btn_label: initial_btn.to_owned(),
        });

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut win_rc = RECT {
            left: 0,
            top: 0,
            right: scale(CLIENT_W_DIP, dpi),
            bottom: scale(CLIENT_H_DIP, dpi),
        };
        let _ = AdjustWindowRectEx(&mut win_rc, style, false, WINDOW_EX_STYLE(0));
        let w = win_rc.right - win_rc.left;
        let h = win_rc.bottom - win_rc.top;
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let title_w = to_wide(&format!("{} v{}", tr(lang, "win_title"), APP_VERSION));
        let state_ptr: *mut SetupState = &mut *state;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            style,
            (sw - w) / 2,
            (sh - h) / 2,
            w,
            h,
            None,
            None,
            inst,
            Some(state_ptr as *const c_void),
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            return;
        }
        state.hwnd = hwnd;

        // Re-query exact per-monitor DPI now that the window exists on its target monitor.
        let exact_dpi = query_window_dpi(hwnd);
        if exact_dpi != state.dpi {
            state.dpi = exact_dpi;
            rebuild_fonts(&mut state);
            let mut adj = RECT {
                left: 0,
                top: 0,
                right: scale(CLIENT_W_DIP, exact_dpi),
                bottom: scale(CLIENT_H_DIP, exact_dpi),
            };
            let _ = AdjustWindowRectEx(&mut adj, style, false, WINDOW_EX_STYLE(0));
            let nw = adj.right - adj.left;
            let nh = adj.bottom - adj.top;
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                (sw - nw) / 2,
                (sh - nh) / 2,
                nw,
                nh,
                SWP_NOZORDER,
            );
        }

        if !app_icon.is_invalid() {
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(app_icon.0 as isize));
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(app_icon.0 as isize));
        }

        let mk = |cls: &str, txt: &str, st_bits: u32, id: i32| -> HWND {
            let cw_s = to_wide(cls);
            let tw_s = to_wide(txt);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(cw_s.as_ptr()),
                PCWSTR::from_raw(tw_s.as_ptr()),
                WINDOW_STYLE(st_bits | WS_CHILD.0 | WS_VISIBLE.0),
                0,
                0,
                10,
                10,
                hwnd,
                HMENU(id as usize as *mut c_void),
                inst,
                None,
            )
            .unwrap_or_default()
        };

        state.lbl_title = mk("STATIC", &format!("{} v{}", tr(lang, "header_install"), APP_VERSION), 0, ID_LBL_TITLE);
        state.lbl_sub = mk(
            "STATIC",
            &format!("{} · {}", tr(lang, "subtitle"), BUILD_DATE),
            0,
            ID_LBL_SUB,
        );
        state.lbl_dir = mk("STATIC", tr(lang, "dir_label"), 0, ID_LBL_DIR);

        state.path_edit = mk(
            "EDIT",
            &def_dir,
            WS_BORDER.0 | WS_TABSTOP.0 | (ES_AUTOHSCROLL as u32),
            ID_PATH_EDIT,
        );
        state.btn_browse = mk("BUTTON", tr(lang, "browse"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), ID_BTN_BROWSE);

        let chk_style = WS_TABSTOP.0 | (BS_OWNERDRAW as u32);
        state.chk_desktop = mk("BUTTON", "", chk_style, ID_CHK_DESKTOP);
        state.chk_startmenu = mk("BUTTON", "", chk_style, ID_CHK_STARTMENU);
        state.chk_explorer = mk("BUTTON", "", chk_style, ID_CHK_EXPLORER);
        if has_shell_payload() {
            state.chk_shell = mk("BUTTON", supercopy::ui::i18n::t("settings.shell.install_dll"), chk_style, ID_CHK_SHELL);
        }
        state.chk_autostart = mk("BUTTON", "", chk_style, ID_CHK_AUTOSTART);
        state.chk_launch = mk("BUTTON", "", chk_style, ID_CHK_LAUNCH);

        let initial_status = match &install_status {
            supercopy::platform::setup_support::InstallStatus::Fresh => {
                tr(lang, "status_ready").to_owned()
            }
            supercopy::platform::setup_support::InstallStatus::Upgrade { installed_version } => {
                format!("v{installed_version} → v{APP_VERSION} ({})", tr(lang, "btn_upgrade"))
            }
            supercopy::platform::setup_support::InstallStatus::UpToDate { installed_version } => {
                format!("v{installed_version} ({})", tr(lang, "btn_reinstall"))
            }
            supercopy::platform::setup_support::InstallStatus::Repair {
                installed_version,
                missing_files,
            } => {
                format!("v{installed_version} — {} ({})", tr(lang, "btn_repair"), missing_files.join(", "))
            }
            supercopy::platform::setup_support::InstallStatus::Downgrade { installed_version } => {
                format!("v{installed_version} → v{APP_VERSION} ({})", tr(lang, "btn_downgrade"))
            }
        };
        state.status_lbl = mk("STATIC", &initial_status, 0, ID_STATUS_LBL);
        state.btn_install = mk("BUTTON", initial_btn, WS_TABSTOP.0 | (BS_OWNERDRAW as u32), ID_BTN_INSTALL);
        state.btn_cancel = mk("BUTTON", tr(lang, "btn_cancel"), WS_TABSTOP.0 | (BS_OWNERDRAW as u32), ID_BTN_CANCEL);

        relayout_controls(&state);

        if AnimateWindow(hwnd, 140, AW_BLEND).is_err() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
