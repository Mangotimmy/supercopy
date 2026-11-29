//! Live debug console toggle (AllocConsole / FreeConsole) — FastCopy console parity.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    AllocConsole, FreeConsole, GetConsoleWindow, GetStdHandle, SetConsoleTitleW, SetStdHandle,
    WriteConsoleW, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnableMenuItem, GetSystemMenu, ShowWindow, MF_BYCOMMAND, MF_DISABLED, MF_GRAYED, SC_CLOSE,
    SW_HIDE, SW_SHOW,
};

static CONSOLE_ACTIVE: AtomicBool = AtomicBool::new(false);
static CONOUT_RAW: AtomicIsize = AtomicIsize::new(0);
static CONIN_RAW: AtomicIsize = AtomicIsize::new(0);
static CONSOLE_MUTEX: Mutex<()> = Mutex::new(());
const LOG_RING_CAPACITY: usize = 5000;
static HISTORY_RING: OnceLock<Mutex<VecDeque<(u64, String)>>> = OnceLock::new();
static LOG_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_CONSOLE_GEN: AtomicU64 = AtomicU64::new(0);

fn history_ring() -> &'static Mutex<VecDeque<(u64, String)>> {
    HISTORY_RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)))
}

/// Monotonically incremented whenever a log line is appended or cleared.
pub fn log_generation() -> u64 {
    LOG_GENERATION.load(Ordering::Acquire)
}

/// Clears the in-memory ring buffer.
pub fn clear_events() {
    if let Ok(mut hist) = history_ring().lock() {
        hist.clear();
    }
    LOG_GENERATION.fetch_add(1, Ordering::Release);
}

/// Returns true if the live debug console is currently open.
pub fn is_console_open() -> bool {
    CONSOLE_ACTIVE.load(Ordering::SeqCst) && unsafe {
        let hwnd = GetConsoleWindow();
        !hwnd.is_invalid() && hwnd.0 != std::ptr::null_mut()
    }
}

/// Logs an event with a timestamp and category tag.
/// Writes to active console if attached, and records in circular memory history.
pub fn log_event(category: &str, message: &str) {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let formatted = format!(
        "[{:02}:{:02}:{:02}.{:03}] [{}] {}\n",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, category, message
    );

    // Buffer in recent memory history (ring buffer, max 5000 lines)
    let gen = LOG_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    if let Ok(mut hist) = history_ring().lock() {
        if hist.len() >= LOG_RING_CAPACITY {
            hist.pop_front();
        }
        hist.push_back((gen, formatted.clone()));
    }

    // Write to console if open
    if is_console_open() {
        console_write(&formatted);
        LAST_CONSOLE_GEN.store(gen, Ordering::Release);
    }
}

/// Convenience wrappers for structured console logging.
pub fn log_info(category: &str, message: &str) {
    log_event(category, message);
}

pub fn log_warn(category: &str, message: &str) {
    log_event(&format!("{category}/WARN"), message);
}

pub fn log_error(category: &str, message: &str) {
    log_event(&format!("{category}/ERR"), message);
}

/// Retrieves a clone of recently buffered event log lines.
pub fn get_recent_events() -> Vec<String> {
    if let Ok(hist) = history_ring().lock() {
        hist.iter().map(|(_, line)| line.clone()).collect()
    } else {
        Vec::new()
    }
}

/// Toggles the live console on or off. Returns the new active state (true = open, false = closed).
pub fn toggle_console() -> bool {
    let _guard = CONSOLE_MUTEX.lock().ok();
    if is_console_open() {
        close_console();
        log_event("SYS", "Live debug console closed by user.");
        false
    } else {
        open_console();
        log_event("SYS", "Live debug console opened by user.");
        true
    }
}

/// Opens the Win32 console, redirects stdout/stderr, disables the X button,
/// and prints the startup banner and recent event history matching FastCopy parity.
pub fn open_console() {
    if is_console_open() {
        return;
    }

    unsafe {
        // If a console window already exists for this process, show it and replay any missed events
        let existing = GetConsoleWindow();
        if !existing.is_invalid() && existing.0 != std::ptr::null_mut() {
            let _ = ShowWindow(existing, SW_SHOW);
            CONSOLE_ACTIVE.store(true, Ordering::SeqCst);
            let last_seen = LAST_CONSOLE_GEN.load(Ordering::Acquire);
            if let Ok(hist) = history_ring().lock() {
                let mut newest = last_seen;
                for (g, line) in hist.iter() {
                    if *g > last_seen {
                        console_write(line);
                        newest = *g;
                    }
                }
                LAST_CONSOLE_GEN.store(newest, Ordering::Release);
            }
            return;
        }

        if AllocConsole().is_ok() {
            CONSOLE_ACTIVE.store(true, Ordering::SeqCst);
            let _ = SetConsoleTitleW(w!("SuperCopy - Live Debug Console"));

            // Redirect stdout and stderr handles to the new console
            let conout = CreateFileW(
                w!("CONOUT$"),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            );
            if let Ok(handle) = conout {
                CONOUT_RAW.store(handle.0 as isize, Ordering::SeqCst);
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, handle);
                let _ = SetStdHandle(STD_ERROR_HANDLE, handle);
            }

            let conin = CreateFileW(
                w!("CONIN$"),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            );
            if let Ok(handle) = conin {
                CONIN_RAW.store(handle.0 as isize, Ordering::SeqCst);
                let _ = SetStdHandle(STD_INPUT_HANDLE, handle);
            }

            // Disable the console window's 'X' (close) menu item so accidental clicks don't terminate SuperCopy
            let hwnd = GetConsoleWindow();
            if !hwnd.is_invalid() && hwnd.0 != std::ptr::null_mut() {
                let menu = GetSystemMenu(hwnd, BOOL(0));
                if !menu.is_invalid() && menu.0 != std::ptr::null_mut() {
                    let _ = EnableMenuItem(menu, SC_CLOSE, MF_BYCOMMAND | MF_DISABLED | MF_GRAYED);
                }
            }

            // Print the FastCopy banner format
            let pid = std::process::id();
            let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
            let banner = format!(
                "=======================================================================\n\
                 SuperCopy Live Debug Console (PID: 0x{:04x}, Thread: 0x{:x})\n\
                 **** Start a console ***\n\
                 If you want to close it, push 'Console' button again.\n\
                 (Please don't use X button... It will terminate SuperCopy process).\n\
                 =======================================================================\n\n",
                pid, thread_id
            );
            console_write(&banner);

            // Replay recent buffered events so user doesn't miss what happened before opening console
            if let Ok(hist) = history_ring().lock() {
                if !hist.is_empty() {
                    console_write("--- [Recent Event History] ---\n");
                    let mut newest = 0u64;
                    for (g, line) in hist.iter() {
                        console_write(line);
                        newest = *g;
                    }
                    LAST_CONSOLE_GEN.store(newest, Ordering::Release);
                    console_write("--- [Live Event Stream Active] ---\n\n");
                }
            }
        } else {
            CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
        }
    }
}

/// Closes and detaches the live console cleanly.
pub fn close_console() {
    CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
    unsafe {
        let hwnd = GetConsoleWindow();
        if !hwnd.is_invalid() && hwnd.0 != std::ptr::null_mut() {
            // Re-enable the system menu close item and hide immediately
            let _ = GetSystemMenu(hwnd, BOOL(1));
            let _ = ShowWindow(hwnd, SW_HIDE);
        }

        // Reset standard handles
        let _ = SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default());
        let _ = SetStdHandle(STD_ERROR_HANDLE, HANDLE::default());
        let _ = SetStdHandle(STD_INPUT_HANDLE, HANDLE::default());

        // Close our CONOUT$ and CONIN$ file handles
        let out_raw = CONOUT_RAW.swap(0, Ordering::SeqCst);
        if out_raw != 0 {
            let _ = CloseHandle(HANDLE(out_raw as *mut std::ffi::c_void));
        }
        let in_raw = CONIN_RAW.swap(0, Ordering::SeqCst);
        if in_raw != 0 {
            let _ = CloseHandle(HANDLE(in_raw as *mut std::ffi::c_void));
        }

        let _ = FreeConsole();
    }
}

/// Writes a string directly to the console output buffer.
pub fn console_write(msg: &str) {
    unsafe {
        if let Ok(h_out) = GetStdHandle(STD_OUTPUT_HANDLE) {
            if !h_out.is_invalid() && h_out.0 != std::ptr::null_mut() {
                let wide: Vec<u16> = msg.encode_utf16().collect();
                let mut written = 0u32;
                let _ = WriteConsoleW(
                    h_out,
                    &wide,
                    Some(&mut written),
                    None,
                );
            }
        }
    }
}
