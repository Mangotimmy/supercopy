//! Runtime DPI entrypoints below the Windows 10 API floor.
use std::sync::OnceLock;
use windows::{
    core::{s, w},
    Win32::{
        Foundation::{BOOL, RECT},
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::WindowsAndMessaging::{
            AdjustWindowRectEx, GetSystemMetrics, SYSTEM_METRICS_INDEX, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
};

pub fn system_metrics_for_dpi(index: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    type Modern = unsafe extern "system" fn(i32, u32) -> i32;
    static MODERN: OnceLock<Option<Modern>> = OnceLock::new();
    unsafe {
        if let Some(function) = MODERN.get_or_init(|| {
            let module = GetModuleHandleW(w!("user32.dll")).ok()?;
            GetProcAddress(module, s!("GetSystemMetricsForDpi")).map(|p| std::mem::transmute::<_, Modern>(p))
        }) {
            function(index.0, dpi)
        } else {
            GetSystemMetrics(index)
        }
    }
}

pub fn adjust_window_rect_for_dpi(
    rect: &mut RECT, style: WINDOW_STYLE, menu: bool, ex_style: WINDOW_EX_STYLE, dpi: u32,
) -> windows::core::Result<()> {
    type Modern = unsafe extern "system" fn(*mut RECT, u32, BOOL, u32, u32) -> BOOL;
    static MODERN: OnceLock<Option<Modern>> = OnceLock::new();
    unsafe {
        if let Some(function) = MODERN.get_or_init(|| {
            let module = GetModuleHandleW(w!("user32.dll")).ok()?;
            GetProcAddress(module, s!("AdjustWindowRectExForDpi")).map(|p| std::mem::transmute::<_, Modern>(p))
        }) {
            function(rect, style.0, menu.into(), ex_style.0, dpi).ok()
        } else {
            AdjustWindowRectEx(rect, style, menu, ex_style)
        }
    }
}
