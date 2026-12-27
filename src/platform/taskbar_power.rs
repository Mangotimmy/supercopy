//! Windows 7 SP1+ Taskbar Progress (`ITaskbarList3`), Sleep Prevention (`SetThreadExecutionState`),
//! and Battery Eco-Throttle detection (`GetSystemPowerStatus`).
//!
//! All APIs are available on Windows 7 SP1 through Windows 11 with zero external dependencies
//! and zero D3D11/GPU involvement.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    SYSTEM_POWER_STATUS,
};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TaskbarList, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
    TBPF_PAUSED,
};

/// Visual state on the Windows Taskbar button progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarState {
    None,
    Indeterminate,
    Normal,
    Paused,
    Error,
}

/// Thin RAII wrapper around `ITaskbarList3` for native Windows Taskbar transfer progress.
#[derive(Default)]
pub struct TaskbarProgress {
    list: Option<ITaskbarList3>,
    initialized: bool,
    last_state: Option<TaskbarState>,
    last_permille: u64,
}

impl TaskbarProgress {
    /// Creates an uninitialized controller (COM object is created lazily on the UI thread).
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_list(&mut self) -> Option<&ITaskbarList3> {
        if !self.initialized {
            self.initialized = true;
            // SAFETY: COM is initialized on the UI thread; `ITaskbarList3` ships on Win7+.
            if let Ok(tb) = unsafe {
                CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            } {
                if unsafe { tb.HrInit() }.is_ok() {
                    self.list = Some(tb);
                }
            }
        }
        self.list.as_ref()
    }

    /// Updates the taskbar progress bar state and completion ratio (`0.0..=1.0`).
    pub fn update(&mut self, hwnd: HWND, state: TaskbarState, progress01: f32) {
        if hwnd.is_invalid() {
            return;
        }
        let permille = ((progress01.clamp(0.0, 1.0)) * 1000.0).round() as u64;
        if self.last_state == Some(state)
            && (state != TaskbarState::Normal && state != TaskbarState::Paused
                || permille == self.last_permille)
        {
            return;
        }
        let Some(tb) = self.ensure_list() else {
            return;
        };
        let flags = match state {
            TaskbarState::None => TBPF_NOPROGRESS,
            TaskbarState::Indeterminate => TBPF_INDETERMINATE,
            TaskbarState::Normal => TBPF_NORMAL,
            TaskbarState::Paused => TBPF_PAUSED,
            TaskbarState::Error => TBPF_ERROR,
        };
        unsafe {
            let _ = tb.SetProgressState(hwnd, flags);
            if matches!(
                state,
                TaskbarState::Normal | TaskbarState::Paused | TaskbarState::Error
            ) {
                let _ = tb.SetProgressValue(hwnd, permille, 1000);
            }
        }
        self.last_state = Some(state);
        self.last_permille = permille;
    }

    /// Clears any progress indicator from the taskbar button.
    pub fn clear(&mut self, hwnd: HWND) {
        self.update(hwnd, TaskbarState::None, 0.0);
    }
}

/// RAII guard that prevents Windows idle system sleep while a transfer is running.
/// Dropping the guard automatically restores normal Windows power management (`ES_CONTINUOUS`).
#[derive(Default)]
pub struct SleepInhibitor {
    active: bool,
}

impl SleepInhibitor {
    /// Creates an inactive inhibitor.
    pub fn new() -> Self {
        Self { active: false }
    }

    /// Enables or disables sleep inhibition idempotently.
    pub fn set_active(&mut self, enable: bool) {
        if self.active == enable {
            return;
        }
        unsafe {
            if enable {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            } else {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
        self.active = enable;
    }

    /// Returns `true` when sleep inhibition is currently held.
    pub fn is_active(&self) -> bool {
        self.active
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.set_active(false);
    }
}

/// Returns `true` when the machine is currently running on battery power (`ACLineStatus == 0`).
pub fn is_on_battery() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid out-parameter on the stack.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        return status.ACLineStatus == 0;
    }
    false
}

/// Returns a recommended eco-throttle speed cap in bytes/sec when `eco_enabled` is true and on
/// battery power, or `user_limit` unchanged when on AC power or eco mode is disabled.
pub fn effective_speed_limit_with_eco(user_limit_bps: u64, eco_enabled: bool, on_battery: bool) -> u64 {
    if !eco_enabled || !on_battery {
        return user_limit_bps;
    }
    const ECO_CAP_BPS: u64 = 30 * 1024 * 1024; // 30 MB/s gentle thermal/battery cap
    if user_limit_bps == 0 {
        ECO_CAP_BPS
    } else {
        user_limit_bps.min(ECO_CAP_BPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eco_throttle_only_caps_on_battery() {
        assert_eq!(effective_speed_limit_with_eco(0, true, false), 0);
        assert_eq!(effective_speed_limit_with_eco(0, false, true), 0);
        assert_eq!(
            effective_speed_limit_with_eco(0, true, true),
            30 * 1024 * 1024
        );
        assert_eq!(
            effective_speed_limit_with_eco(10 * 1024 * 1024, true, true),
            10 * 1024 * 1024
        );
        assert_eq!(
            effective_speed_limit_with_eco(100 * 1024 * 1024, true, true),
            30 * 1024 * 1024
        );
    }

    #[test]
    fn sleep_inhibitor_toggles_cleanly() {
        let mut guard = SleepInhibitor::new();
        assert!(!guard.is_active());
        guard.set_active(true);
        assert!(guard.is_active());
        guard.set_active(false);
        assert!(!guard.is_active());
    }
}
