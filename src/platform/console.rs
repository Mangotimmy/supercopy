//! Process-isolated Live Debug Console (`SuperCopy.exe --console-viewer <pipe>`).
//!
//! Running `AllocConsole()` inside the main `SuperCopy.exe` process causes clicking the terminal
//! window's `X` button (especially under Windows 11 Windows Terminal, which ignores `SC_CLOSE`
//! disabling) to deliver an unstoppable `CTRL_CLOSE_EVENT` that terminates the entire application.
//!
//! Instead, `open_console()` creates a local Windows Named Pipe and spawns a lightweight detached
//! child instance of `SuperCopy.exe --console-viewer <pipe_name>` bound to a Job Object
//! (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). Clicking `X` on the terminal closes ONLY the viewer
//! child process; `SuperCopy.exe` detects the broken pipe, marks the console closed, and keeps
//! running completely unaffected.

use std::collections::VecDeque;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_WRITE,
    OPEN_EXISTING, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Console::{
    AllocConsole, GetStdHandle, SetConsoleOutputCP, SetConsoleTitleW, SetStdHandle, WriteConsoleW,
    STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const LOG_RING_CAPACITY: usize = 5000;

static CONSOLE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PIPE_SEQ: AtomicU64 = AtomicU64::new(0);
static CONSOLE_MUTEX: Mutex<()> = Mutex::new(());
static HISTORY_RING: OnceLock<Mutex<VecDeque<(u64, String)>>> = OnceLock::new();
static LOG_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_CONSOLE_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_SESSION: OnceLock<Mutex<Option<ConsoleSession>>> = OnceLock::new();

struct ConsoleSession {
    tx: Option<Sender<String>>,
    child: Option<Child>,
    job_raw: isize,
}

impl ConsoleSession {
    fn shutdown(&mut self) {
        // Dropping `tx` causes the writer thread to disconnect and close the Named Pipe,
        // which sends EOF to `--console-viewer` so it exits cleanly.
        self.tx.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if self.job_raw != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.job_raw as *mut core::ffi::c_void));
            }
            self.job_raw = 0;
        }
    }
}

impl Drop for ConsoleSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn history_ring() -> &'static Mutex<VecDeque<(u64, String)>> {
    HISTORY_RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY)))
}

fn active_session() -> &'static Mutex<Option<ConsoleSession>> {
    ACTIVE_SESSION.get_or_init(|| Mutex::new(None))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Builds a unique local Named Pipe path for a console viewer session.
pub fn make_console_pipe_name(pid: u32, seq: u64) -> String {
    format!(r"\\.\pipe\SuperCopyLog-{pid}-{seq}")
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

/// Returns `true` if the detached live debug console viewer is currently open.
pub fn is_console_open() -> bool {
    if !CONSOLE_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    if let Ok(mut slot) = active_session().lock() {
        if let Some(sess) = slot.as_mut() {
            if let Some(child) = sess.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    // Viewer process exited (user clicked X on the terminal window).
                    sess.child = None;
                    sess.tx.take();
                    if sess.job_raw != 0 {
                        unsafe {
                            let _ = CloseHandle(HANDLE(sess.job_raw as *mut core::ffi::c_void));
                        }
                        sess.job_raw = 0;
                    }
                    *slot = None;
                    CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
                    return false;
                }
                return true;
            }
        }
    }
    CONSOLE_ACTIVE.load(Ordering::SeqCst)
}

/// Logs an event with a timestamp and category tag.
/// Writes to the active console viewer if open, and records in circular memory history.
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

    // Forward to detached console viewer if active
    if CONSOLE_ACTIVE.load(Ordering::Acquire) {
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

unsafe fn attach_kill_on_close_job(child: &Child) -> isize {
    let Ok(job) = CreateJobObjectW(None, None) else {
        return 0;
    };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const core::ffi::c_void,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    )
    .is_ok();
    if !ok {
        let _ = CloseHandle(job);
        return 0;
    }
    let proc_handle = HANDLE(child.as_raw_handle() as *mut core::ffi::c_void);
    if AssignProcessToJobObject(job, proc_handle).is_err() {
        let _ = CloseHandle(job);
        return 0;
    }
    job.0 as isize
}

fn write_all_pipe(pipe: HANDLE, bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let mut written = 0u32;
        let ok = unsafe { WriteFile(pipe, Some(&bytes[offset..]), Some(&mut written), None) }.is_ok();
        if !ok || written == 0 {
            return false;
        }
        offset += written as usize;
    }
    true
}

/// Opens a process-isolated live debug console window and replays recent event history.
/// Clicking `X` on the terminal window closes only the child viewer and never terminates SuperCopy.
pub fn open_console() {
    if is_console_open() {
        return;
    }

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let pid = std::process::id();
    let seq = PIPE_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    let pipe_name = make_console_pipe_name(pid, seq);
    let pipe_w = to_wide(&pipe_name);

    let pipe_handle = unsafe {
        CreateNamedPipeW(
            PCWSTR::from_raw(pipe_w.as_ptr()),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1,
            65_536,
            0,
            0,
            None,
        )
    };
    if pipe_handle == INVALID_HANDLE_VALUE || pipe_handle.is_invalid() {
        return;
    }

    // Spawn the isolated viewer helper (`SuperCopy.exe --console-viewer <pipe_name>`).
    // The child allocates its own console so clicking X sends CTRL_CLOSE_EVENT only to the child.
    let child = match Command::new(&exe)
        .arg("--console-viewer")
        .arg(&pipe_name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(pipe_handle);
            }
            return;
        }
    };

    let job_raw = unsafe { attach_kill_on_close_job(&child) };
    let (tx, rx) = mpsc::channel::<String>();

    // Snapshot banner + recent history before storing the session
    let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let banner = format!(
        "=======================================================================\n\
         SuperCopy Live Debug Console (PID: 0x{:04x}, Thread: 0x{:x})\n\
         Process-isolated viewer — closing this window (X) is completely safe\n\
         and will NOT terminate SuperCopy.\n\
         =======================================================================\n\n",
        pid, thread_id
    );
    let mut initial_lines = vec![banner];
    if let Ok(hist) = history_ring().lock() {
        if !hist.is_empty() {
            initial_lines.push("--- [Recent Event History] ---\n".to_string());
            let mut newest = 0u64;
            for (g, line) in hist.iter() {
                initial_lines.push(line.clone());
                newest = *g;
            }
            LAST_CONSOLE_GEN.store(newest, Ordering::Release);
            initial_lines.push("--- [Live Event Stream Active] ---\n\n".to_string());
        }
    }

    if let Ok(mut slot) = active_session().lock() {
        if let Some(mut old) = slot.take() {
            old.shutdown();
        }
        *slot = Some(ConsoleSession {
            tx: Some(tx),
            child: Some(child),
            job_raw,
        });
    }
    CONSOLE_ACTIVE.store(true, Ordering::SeqCst);

    let pipe_raw = pipe_handle.0 as isize;
    std::thread::spawn(move || {
        let pipe = HANDLE(pipe_raw as *mut core::ffi::c_void);
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        // `ERROR_PIPE_CONNECTED` (535) means the client connected before ConnectNamedPipe ran.
        let ok = connected.is_ok()
            || connected
                .err()
                .map(|e| e.code().0 as u32 == 0x8007_0217 || (e.code().0 & 0xFFFF) == 535)
                .unwrap_or(false);
        if ok {
            let mut alive = true;
            for line in initial_lines {
                if !write_all_pipe(pipe, line.as_bytes()) {
                    alive = false;
                    break;
                }
            }
            while alive {
                match rx.recv() {
                    Ok(msg) => {
                        if !write_all_pipe(pipe, msg.as_bytes()) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        unsafe {
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        }
        CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
    });
}

/// Closes the detached live console cleanly.
pub fn close_console() {
    CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
    if let Ok(mut slot) = active_session().lock() {
        if let Some(mut sess) = slot.take() {
            sess.shutdown();
        }
    }
}

/// Writes a string directly to the active detached console viewer pipe.
pub fn console_write(msg: &str) {
    if !CONSOLE_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let broken = if let Ok(slot) = active_session().lock() {
        if let Some(sess) = slot.as_ref() {
            if let Some(tx) = sess.tx.as_ref() {
                tx.send(msg.to_string()).is_err()
            } else {
                true
            }
        } else {
            true
        }
    } else {
        false
    };
    if broken {
        CONSOLE_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Entry point for the detached child process (`SuperCopy.exe --console-viewer <pipe_name>`).
/// Allocates its own Windows console (isolated from the main GUI process) and streams UTF-8 log
/// output from the Named Pipe until EOF or until the user clicks `X`.
pub fn run_console_viewer(pipe_name: &str) -> u8 {
    unsafe {
        if AllocConsole().is_err() {
            return 1;
        }
        let _ = SetConsoleOutputCP(65001);
        let _ = SetConsoleTitleW(w!("SuperCopy - Live Debug Console"));
        if let Ok(conout) = CreateFileW(
            w!("CONOUT$"),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, conout);
            let _ = SetStdHandle(STD_ERROR_HANDLE, conout);
        }
    }

    // Retry briefly while the parent finishes ConnectNamedPipe.
    let mut file_opt = None;
    for _ in 0..40 {
        match std::fs::File::open(pipe_name) {
            Ok(f) => {
                file_opt = Some(f);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let Some(mut pipe) = file_opt else {
        return 1;
    };

    let mut buf = [0u8; 8192];
    let mut pending = Vec::<u8>::new();
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                // Flush valid UTF-8 prefix without splitting multi-byte CJK characters.
                let valid_len = match std::str::from_utf8(&pending) {
                    Ok(_) => pending.len(),
                    Err(e) => e.valid_up_to(),
                };
                if valid_len > 0 {
                    let text = String::from_utf8_lossy(&pending[..valid_len]).into_owned();
                    pending.drain(..valid_len);
                    write_to_own_console(&text);
                }
            }
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        let text = String::from_utf8_lossy(&pending).into_owned();
        write_to_own_console(&text);
    }
    0
}

/// Returns up to the newest `limit` buffered console log lines for crash/diagnostic snapshots.
pub fn recent_lines(limit: usize) -> Vec<String> {
    let all = get_recent_events();
    if all.len() <= limit {
        all
    } else {
        all[all.len() - limit..].to_vec()
    }
}

fn write_to_own_console(msg: &str) {
    unsafe {
        if let Ok(h_out) = GetStdHandle(STD_OUTPUT_HANDLE) {
            if !h_out.is_invalid() && !h_out.0.is_null() {
                let wide: Vec<u16> = msg.encode_utf16().collect();
                let mut written = 0u32;
                let _ = WriteConsoleW(h_out, &wide, Some(&mut written), None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_format_and_ring_buffer_work() {
        let p = make_console_pipe_name(1234, 7);
        assert_eq!(p, r"\\.\pipe\SuperCopyLog-1234-7");
        clear_events();
        let before = log_generation();
        log_info("TEST", "console ring smoke");
        assert!(log_generation() > before);
        assert!(get_recent_events()
            .iter()
            .any(|line| line.contains("[TEST] console ring smoke")));
    }
}
