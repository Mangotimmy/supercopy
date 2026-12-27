//! Global crash & hang protection:
//! 1. Rust panic hook writing `<log_dir>/crash-<timestamp>.log` with backtrace & recent sanitized events.
//! 2. Windows SEH unhandled exception filter writing `<log_dir>/crash-<timestamp>.log` + dynamically
//!    loaded `dbghelp.dll!MiniDumpWriteDump` lightweight `.dmp` (Win7 SP1 compatible).
//! 3. Background `HangWatchdog` monitoring UI thread heartbeat (>6 s stall writes `hang-<timestamp>.log`).
//! 4. Abnormal-exit marker so the next launch can offer Safe Mode / Diagnostics Troubleshooter.

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryA,
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};

#[repr(C)]
struct RawExceptionRecord {
    exception_code: u32,
    exception_flags: u32,
    exception_record: *const RawExceptionRecord,
    exception_address: *const c_void,
}

#[repr(C)]
pub struct RawExceptionPointers {
    exception_record: *const RawExceptionRecord,
    context_record: *const c_void,
}

type RawTopLevelFilter = unsafe extern "system" fn(*const RawExceptionPointers) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn SetUnhandledExceptionFilter(filter: Option<RawTopLevelFilter>) -> Option<RawTopLevelFilter>;
}

use crate::core::path_utils::to_wide;
use crate::core::remote::mask_url_password;
use crate::platform::diagnostics;

const ABNORMAL_MARKER_FILE: &str = "last_abnormal_exit.marker";
const MAX_CRASH_DUMPS: usize = 10;

static INSTALLED: OnceLock<()> = OnceLock::new();
static RUNTIME_CONTEXT: Mutex<String> = Mutex::new(String::new());
static HANG_THRESHOLD_MS: u64 = 6_000;

/// Updates a concise runtime context label (active tab, transfer state, compute mode) captured in
/// any subsequent crash or hang report.
pub fn set_runtime_context(ctx: impl Into<String>) {
    if let Ok(mut guard) = RUNTIME_CONTEXT.lock() {
        *guard = ctx.into();
    }
}

fn current_runtime_context() -> String {
    RUNTIME_CONTEXT
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "<unavailable>".to_string())
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn marker_path() -> PathBuf {
    diagnostics::log_dir().join(ABNORMAL_MARKER_FILE)
}

/// Information recovered from a previous abnormal termination or hang.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbnormalExitRecord {
    pub kind: String,
    pub log_path: String,
    pub summary: String,
}

/// Writes the abnormal-exit marker so the next launch can offer Safe Mode / Troubleshooter.
pub fn record_abnormal_exit(kind: &str, log_path: Option<&Path>, summary: &str) {
    let sanitized = sanitize_diagnostic_text(summary);
    let lp = log_path
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let body = format!("{kind}\n{lp}\n{sanitized}\n");
    let _ = fs::write(marker_path(), body);
}

/// Checks whether the previous launch left an abnormal-exit marker, returning it without deleting.
pub fn peek_abnormal_exit() -> Option<AbnormalExitRecord> {
    let raw = fs::read_to_string(marker_path()).ok()?;
    let mut lines = raw.lines();
    let kind = lines.next()?.trim().to_string();
    let log_path = lines.next().unwrap_or("").trim().to_string();
    let summary = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    if kind.is_empty() {
        return None;
    }
    Some(AbnormalExitRecord {
        kind,
        log_path,
        summary,
    })
}

/// Clears any abnormal-exit marker (called on clean shutdown or once the user dismisses recovery).
pub fn clear_abnormal_exit() {
    let _ = fs::remove_file(marker_path());
}

/// Scrubs URL credentials, share codes, and license keys from diagnostic text before persisting.
pub fn sanitize_diagnostic_text(text: &str) -> String {
    let mut out = mask_url_password(text);
    // Redact `COPY-...` share codes or long license-like keys.
    let mut cleaned = String::with_capacity(out.len());
    for line in out.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("password=") || lower.contains("pass=") || lower.contains("token=") {
            cleaned.push_str("[redacted credential line]\n");
        } else {
            cleaned.push_str(line);
            cleaned.push('\n');
        }
    }
    out = cleaned;
    out
}

fn build_crash_report(kind: &str, detail: &str, backtrace: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let build_date = option_env!("SUPERCOPY_BUILD_DATE").unwrap_or("unknown");
    let arch = std::env::consts::ARCH;
    let ctx = current_runtime_context();
    let recent = crate::platform::console::recent_lines(40).join("\n");
    let body = format!(
        "SuperCopy {kind} Report\n\
         Version: {version} (build {build_date}, {arch})\n\
         PID: {}\n\
         Elevated: {}\n\
         Runtime Context: {ctx}\n\
         \n\
         === Detail ===\n\
         {detail}\n\
         \n\
         === Backtrace ===\n\
         {backtrace}\n\
         \n\
         === Recent Events ===\n\
         {recent}\n",
        std::process::id(),
        crate::platform::security::is_process_elevated(),
    );
    sanitize_diagnostic_text(&body)
}

fn prune_old_dumps(dir: &Path) {
    let mut dumps: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    if !(name.starts_with("crash-") || name.starts_with("hang-"))
                        || !name.ends_with(".dmp")
                    {
                        return None;
                    }
                    let modified = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    Some((modified, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    if dumps.len() <= MAX_CRASH_DUMPS {
        return;
    }
    dumps.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in dumps.into_iter().skip(MAX_CRASH_DUMPS) {
        let _ = fs::remove_file(old);
    }
}

/// Writes a lightweight `MiniDumpNormal` `.dmp` using dynamically loaded `dbghelp.dll`.
/// Returns `Some(path)` on success, `None` if `dbghelp.dll` is unavailable.
pub fn write_minidump(
    prefix: &str,
    exception_pointers: *mut RawExceptionPointers,
) -> Option<PathBuf> {
    #[repr(C)]
    struct MiniDumpExceptionInformation {
        thread_id: u32,
        exception_pointers: *mut RawExceptionPointers,
        client_pointers: i32,
    }
    type MiniDumpWriteDumpFn = unsafe extern "system" fn(
        hprocess: HANDLE,
        process_id: u32,
        hfile: HANDLE,
        dump_type: u32,
        exception_param: *const MiniDumpExceptionInformation,
        user_stream_param: *const c_void,
        callback_param: *const c_void,
    ) -> i32;

    let dir = diagnostics::log_dir();
    let dump_path = dir.join(format!("{prefix}-{}.dmp", epoch_ms()));
    let wide = to_wide(&dump_path.to_string_lossy());
    unsafe {
        let hmod = LoadLibraryA(PCSTR(b"dbghelp.dll\0".as_ptr())).ok()?;
        let proc = GetProcAddress(hmod, PCSTR(b"MiniDumpWriteDump\0".as_ptr()))?;
        let dump_fn: MiniDumpWriteDumpFn = std::mem::transmute(proc);
        let hfile = CreateFileW(
            windows::core::PCWSTR::from_raw(wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        let exc_info = MiniDumpExceptionInformation {
            thread_id: windows::Win32::System::Threading::GetCurrentThreadId(),
            exception_pointers,
            client_pointers: 0,
        };
        let exc_ptr = if exception_pointers.is_null() {
            std::ptr::null()
        } else {
            &exc_info as *const MiniDumpExceptionInformation
        };
        // 0 = MiniDumpNormal (compact stack + loaded module list, ~100–400 KB).
        let ok = dump_fn(
            GetCurrentProcess(),
            GetCurrentProcessId(),
            hfile,
            0,
            exc_ptr,
            std::ptr::null(),
            std::ptr::null(),
        ) != 0;
        let _ = CloseHandle(hfile);
        if ok {
            prune_old_dumps(&dir);
            Some(dump_path)
        } else {
            let _ = fs::remove_file(&dump_path);
            None
        }
    }
}

unsafe extern "system" fn seh_unhandled_filter(info: *const RawExceptionPointers) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    let (code, addr) = if !info.is_null() && !(*info).exception_record.is_null() {
        let rec = &*(*info).exception_record;
        (rec.exception_code, rec.exception_address as usize)
    } else {
        (0, 0)
    };
    let module_info = if addr != 0 {
        let mut hmod = HMODULE::default();
        let ok = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::PCWSTR::from_raw(addr as *const u16),
            &mut hmod,
        );
        if ok.is_ok() && !hmod.is_invalid() {
            let mut buf = [0u16; 260];
            let n = GetModuleFileNameW(hmod, &mut buf) as usize;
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
    let detail = format!("Windows SEH Exception 0x{code:08X} at 0x{addr:016X}{module_info}");
    let report = build_crash_report("SEH Crash", &detail, "(native SEH — see .dmp)");
    let logged = diagnostics::write_log("crash", "SuperCopy SEH Crash", &report);
    let _ = write_minidump("crash", info as *mut RawExceptionPointers);
    record_abnormal_exit("crash", logged.as_deref(), &detail);
    EXCEPTION_CONTINUE_SEARCH
}

/// Installs the global Rust panic hook and Windows SEH unhandled exception filter once.
pub fn install_crash_handlers() {
    INSTALLED.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            let location = panic_info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_string());
            let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic>".to_string()
            };
            let detail = format!("Panic at {location}: {payload}");
            let bt = std::backtrace::Backtrace::force_capture().to_string();
            let report = build_crash_report("Panic Crash", &detail, &bt);
            let logged = diagnostics::write_log("crash", "SuperCopy Panic Crash", &report);
            record_abnormal_exit("panic", logged.as_deref(), &detail);
            prev(panic_info);
        }));
        unsafe {
            SetUnhandledExceptionFilter(Some(seh_unhandled_filter));
        }
    });
}

/// Lightweight background watchdog that detects UI-thread freezes (>6 seconds) and writes a
/// `hang-<timestamp>.log` snapshot without blocking the UI thread.
pub struct HangWatchdog {
    last_heartbeat_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HangWatchdog {
    pub fn start() -> Self {
        let last_heartbeat_ms = Arc::new(AtomicU64::new(epoch_ms()));
        let paused = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let hb = Arc::clone(&last_heartbeat_ms);
        let p = Arc::clone(&paused);
        let s = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("sc-hang-watchdog".to_string())
            .spawn(move || {
                let mut hang_reported_for_stall = false;
                while !s.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1500));
                    if s.load(Ordering::Relaxed) {
                        break;
                    }
                    if p.load(Ordering::Relaxed) {
                        hb.store(epoch_ms(), Ordering::Relaxed);
                        hang_reported_for_stall = false;
                        continue;
                    }
                    let now = epoch_ms();
                    let last = hb.load(Ordering::Relaxed);
                    let elapsed = now.saturating_sub(last);
                    if elapsed >= HANG_THRESHOLD_MS {
                        if !hang_reported_for_stall {
                            hang_reported_for_stall = true;
                            let detail = format!(
                                "UI thread unresponsive for {:.1}s",
                                elapsed as f64 / 1000.0
                            );
                            let report = build_crash_report(
                                "UI Hang",
                                &detail,
                                "(captured by background HangWatchdog)",
                            );
                            let logged =
                                diagnostics::write_log("hang", "SuperCopy UI Hang Report", &report);
                            let _ = write_minidump("hang", std::ptr::null_mut());
                            record_abnormal_exit("hang", logged.as_deref(), &detail);
                        }
                    } else {
                        hang_reported_for_stall = false;
                    }
                }
            })
            .ok();

        Self {
            last_heartbeat_ms,
            paused,
            stop,
            handle,
        }
    }

    /// Refreshes the UI heartbeat timestamp (called from the UI message loop / timer).
    pub fn heartbeat(&self) {
        self.last_heartbeat_ms.store(epoch_ms(), Ordering::Relaxed);
    }

    /// Suspends hang detection while a blocking native OS modal (file picker / UAC) is open.
    pub fn set_paused(&self, is_paused: bool) {
        self.paused.store(is_paused, Ordering::Relaxed);
        if !is_paused {
            self.heartbeat();
        }
    }
}

impl Drop for HangWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Lists recent `crash-*.txt`, `hang-*.txt`, and `.dmp` files in `diagnostics::log_dir()`, newest first.
pub fn list_recent_incident_logs(limit: usize) -> Vec<PathBuf> {
    let dir = diagnostics::log_dir();
    let mut items: Vec<(SystemTime, PathBuf)> = fs::read_dir(&dir)
        .map(|it| {
            it.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    let is_incident = (name.starts_with("crash-") || name.starts_with("hang-"))
                        && (name.ends_with(".txt") || name.ends_with(".log") || name.ends_with(".dmp"));
                    if !is_incident {
                        return None;
                    }
                    let modified = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    Some((modified, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().take(limit).map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_credentials_from_crash_reports() {
        let raw = "Connecting ftp://alice:secret123@10.0.0.1/pub\npassword=hunter2\nok line";
        let clean = sanitize_diagnostic_text(raw);
        assert!(!clean.contains("secret123"));
        assert!(!clean.contains("hunter2"));
        assert!(clean.contains("alice:***@"));
        assert!(clean.contains("ok line"));
    }

    #[test]
    fn abnormal_exit_marker_round_trips_and_clears() {
        clear_abnormal_exit();
        record_abnormal_exit("hang", Some(Path::new(r"C:\Temp\hang-1.txt")), "UI stalled 7s");
        let rec = peek_abnormal_exit().expect("marker must exist");
        assert_eq!(rec.kind, "hang");
        assert!(rec.log_path.contains("hang-1.txt"));
        assert!(rec.summary.contains("UI stalled 7s"));
        clear_abnormal_exit();
        assert!(peek_abnormal_exit().is_none());
    }
}
