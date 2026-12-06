//! Global FFI unwind protection, standalone panic hooks, worker panic guards, and Win7-safe
//! Per-Monitor V2 DPI window-rect sizing helpers.

use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::core::PCSTR;
use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_LONG_PTR_INDEX, WINDOW_STYLE,
};

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// Guards any `extern "system"` Win32 callback or COM method so a Rust panic never unwinds
/// across an FFI boundary (which would immediately abort the process).
#[inline]
pub fn ffi_guard<T, F>(tag: &'static str, fallback: T, f: F) -> T
where
    F: FnOnce() -> T,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(val) => val,
        Err(payload) => {
            let msg = panic_payload_to_string(payload);
            crate::platform::console::log_error(
                "FFI_PANIC",
                &format!("Caught panic inside {tag}: {msg}"),
            );
            fallback
        }
    }
}

/// Runs a background worker closure inside `catch_unwind` and invokes `on_panic(message)`
/// if it unwinds so UI state never hangs waiting for a `PostMessageW` completion event.
pub fn run_worker_guarded<F, E>(tag: &'static str, on_panic: E, f: F)
where
    F: FnOnce(),
    E: FnOnce(String),
{
    if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
        let msg = panic_payload_to_string(payload);
        crate::platform::console::log_error(
            "WORKER_PANIC",
            &format!("Worker '{tag}' panicked: {msg}"),
        );
        on_panic(msg);
    }
}

/// Installs a process-wide panic hook for standalone GUI tools (`setup.exe`, `keygen.exe`)
/// so unexpected panics are logged to `%TEMP%\supercopy_<app>_panic.log` instead of vanishing.
pub fn install_standalone_panic_hook(app_name: &'static str) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        };
        let line = format!("[{app_name}] PANIC at {loc}: {payload}\n");
        let log_path = std::env::temp_dir().join(format!("supercopy_{app_name}_panic.log"));
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
        prev(info);
    }));
}

/// Win7-SP1-safe wrapper around `AdjustWindowRectExForDpi` (Win10 1607+), falling back to
/// `AdjustWindowRectEx` on older Windows builds.
pub fn adjust_window_rect_for_dpi(
    rect: &mut RECT,
    style: WINDOW_STYLE,
    has_menu: bool,
    ex_style: WINDOW_EX_STYLE,
    dpi: u32,
) -> bool {
    type FnAdjustForDpi =
        unsafe extern "system" fn(*mut RECT, u32, BOOL, u32, u32) -> BOOL;

    let eff_dpi = if dpi == 0 { 96 } else { dpi };
    unsafe {
        if let Ok(user32) = GetModuleHandleA(PCSTR(b"user32.dll\0".as_ptr())) {
            if let Some(proc_addr) =
                GetProcAddress(user32, PCSTR(b"AdjustWindowRectExForDpi\0".as_ptr()))
            {
                let func: FnAdjustForDpi = std::mem::transmute(proc_addr);
                return func(rect, style.0, BOOL(i32::from(has_menu)), ex_style.0, eff_dpi)
                    .as_bool();
            }
        }
        AdjustWindowRectEx(rect, style, has_menu, ex_style).is_ok()
    }
}

/// Cross-architecture `SetWindowLongPtrW` wrapper (`windows 0.58` aliases `SetWindowLongPtrW`
/// to `SetWindowLongW(..., i32)` on 32-bit `i686` and uses `isize` on 64-bit targets).
#[inline]
pub unsafe fn set_window_long_ptr(
    hwnd: HWND,
    index: WINDOW_LONG_PTR_INDEX,
    value: isize,
) -> isize {
    #[cfg(target_pointer_width = "32")]
    {
        SetWindowLongPtrW(hwnd, index, value as i32) as isize
    }
    #[cfg(target_pointer_width = "64")]
    {
        SetWindowLongPtrW(hwnd, index, value)
    }
}
