//! Shell notification-area icon — port of `src/ui/TrayIcon.h` (DESIGN.md section 11).
//!
//! Lives in `platform` (not `ui`) because it is an OS integration point, not Direct2D rendering.
//! The owner window receives [`TRAY_MESSAGE`] with `lParam` set to the shell mouse message; the UI
//! thread then calls [`TrayIcon::show_context_menu`].
//!
//! Every balloon is silent by contract: `NIIF_NOSOUND` is always set (the app is visual-only).

use core::mem::size_of;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW, SetForegroundWindow,
    SetMenuDefaultItem, TrackPopupMenu, HICON, MF_ENABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

/// Message posted to the owner window for notification-area mouse events.
pub const TRAY_MESSAGE: u32 = WM_APP + 20;
/// Notification-area icon id.
pub const ICON_ID: u32 = 1;

const SELF_TEST_ICON_ID: u32 = 0x5E1F;

/// Commands returned by [`TrayIcon::show_context_menu`] (port of `TrayIcon::MenuCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuCommand {
    /// Show the main window.
    Open = 1,
    /// Pause/resume the active run.
    PauseResume = 2,
    /// Cancel the active run.
    Cancel = 3,
    /// Open the settings dialog.
    Settings = 4,
    /// Exit the application.
    Exit = 5,
    /// Check for updates.
    CheckUpdates = 6,
}

impl TrayMenuCommand {
    /// Numeric command id used by the popup menu.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Notification-area icon state (port of `class TrayIcon`).
pub struct TrayIcon {
    data: NOTIFYICONDATAW,
    added: bool,
    last_icon: isize,
    last_tooltip: String,
}

impl TrayIcon {
    /// Creates a detached icon state (nothing is shown until [`TrayIcon::add`]).
    pub fn new() -> Self {
        Self {
            data: NOTIFYICONDATAW::default(),
            added: false,
            last_icon: 0,
            last_tooltip: String::new(),
        }
    }

    /// Adds the icon to the notification area.
    ///
    /// Port of `TrayIcon::Add`.
    pub fn add(&mut self, owner: HWND, icon: HICON, tooltip: &str) -> bool {
        if self.added {
            // Re-registration must be a real NIM_ADD, so drop stale registration first.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) };
            self.added = false;
        }

        fill_common(&mut self.data, owner, icon, tooltip);

        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &self.data) };
        if ok.as_bool() {
            self.added = true;
            self.last_icon = icon.0 as isize;
            self.last_tooltip = tooltip.to_owned();
            true
        } else {
            false
        }
    }

    /// Updates icon and tooltip of an already-added icon.
    ///
    /// Skips the synchronous `Shell_NotifyIconW` Explorer IPC call when neither icon nor tooltip
    /// changed, and avoids re-sending `NIF_ICON` when only the tooltip text changed.
    ///
    /// Port of `TrayIcon::Update`.
    pub fn update(&mut self, icon: HICON, tooltip: &str) -> bool {
        if !self.added {
            return false;
        }
        let icon_raw = icon.0 as isize;
        let icon_changed = icon_raw != self.last_icon;
        let tip_changed = tooltip != self.last_tooltip.as_str();
        if !icon_changed && !tip_changed {
            return true;
        }
        self.data.uFlags = if icon_changed {
            NIF_ICON | NIF_TIP
        } else {
            NIF_TIP
        };
        if icon_changed {
            self.data.hIcon = icon;
        }
        self.data.szTip = encode_fixed_utf16(tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data).as_bool() };
        if ok {
            self.last_icon = icon_raw;
            self.last_tooltip.clear();
            self.last_tooltip.push_str(tooltip);
        }
        ok
    }

    /// Removes the icon from the notification area (safe to call repeatedly).
    ///
    /// Port of `TrayIcon::Remove`.
    pub fn remove(&mut self) {
        if !self.added {
            return;
        }
        self.data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) };
        self.added = false;
        self.last_icon = 0;
        self.last_tooltip.clear();
    }

    /// True while the icon is registered with the shell.
    pub fn is_added(&self) -> bool {
        self.added
    }

    /// Forces the next [`TrayIcon::add`] to issue a real `NIM_ADD` (Explorer restarts drop the
    /// icon without telling the app; `TaskbarCreated` uses this).
    pub fn invalidate(&mut self) {
        self.added = false;
    }

    /// Re-adds the icon after an Explorer restart.
    pub fn re_add(&mut self, owner: HWND, icon: HICON, tooltip: &str) -> bool {
        self.invalidate();
        self.add(owner, icon, tooltip)
    }

    /// Balloon flags: always `NIIF_NOSOUND`, plus `NIIF_WARNING` or `NIIF_INFO`.
    ///
    /// Port of `TrayIcon::BalloonInfoFlags`.
    pub fn balloon_info_flags(warning: bool) -> u32 {
        (NIIF_NOSOUND | if warning { NIIF_WARNING } else { NIIF_INFO }).0
    }

    /// Shows a silent balloon notification (never plays a sound).
    ///
    /// Port of `TrayIcon::ShowBalloon`.
    pub fn show_balloon(&self, title: &str, text: &str, warning: bool) -> bool {
        if !self.added {
            return false;
        }
        let mut data = self.data;
        data.uFlags = NIF_INFO;
        let h_icon = self.data.hIcon;
        if !warning && !h_icon.is_invalid() {
            // Show the real SuperCopy app icon in the notification banner (silent).
            data.hBalloonIcon = h_icon;
            data.dwInfoFlags = windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS(
                (NIIF_NOSOUND
                    | windows::Win32::UI::Shell::NIIF_USER
                    | windows::Win32::UI::Shell::NIIF_LARGE_ICON)
                    .0,
            );
        } else {
            data.dwInfoFlags =
                windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS(Self::balloon_info_flags(warning));
        }
        data.szInfoTitle = encode_fixed_utf16(title);
        data.szInfo = encode_fixed_utf16(text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() }
    }

    /// Shows the Open/Pause-Resume/Cancel/Settings/Check-updates/Exit popup menu and returns the
    /// selected [`TrayMenuCommand`], or `None` when the menu was dismissed.
    ///
    /// Port of `TrayIcon::ShowContextMenu`.
    pub fn show_context_menu(
        &self,
        owner: HWND,
        running: bool,
        paused: bool,
    ) -> Option<TrayMenuCommand> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TrayMenuCommand::Open.as_u32() as usize,
                w!("Open SuperCopy"),
            );
            let _ = SetMenuDefaultItem(menu, TrayMenuCommand::Open.as_u32(), 0);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let run_flags = MF_STRING | if running { MF_ENABLED } else { MF_GRAYED };
            let pause_text = if paused { w!("Resume") } else { w!("Pause") };
            let _ = AppendMenuW(
                menu,
                run_flags,
                TrayMenuCommand::PauseResume.as_u32() as usize,
                pause_text,
            );
            let _ = AppendMenuW(
                menu,
                run_flags,
                TrayMenuCommand::Cancel.as_u32() as usize,
                w!("Cancel"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TrayMenuCommand::Settings.as_u32() as usize,
                w!("Settings..."),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TrayMenuCommand::CheckUpdates.as_u32() as usize,
                w!("Check for Updates..."),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TrayMenuCommand::Exit.as_u32() as usize,
                w!("Exit"),
            );

            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let _ = SetForegroundWindow(owner);

            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                0,
                owner,
                None,
            );

            let _ = DestroyMenu(menu);
            let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));

            match command.0 as u32 {
                1 => Some(TrayMenuCommand::Open),
                2 => Some(TrayMenuCommand::PauseResume),
                3 => Some(TrayMenuCommand::Cancel),
                4 => Some(TrayMenuCommand::Settings),
                5 => Some(TrayMenuCommand::Exit),
                6 => Some(TrayMenuCommand::CheckUpdates),
                _ => None,
            }
        }
    }

    /// Proves `Shell_NotifyIconW` integration (add/update/delete of a separate icon id) without
    /// user interaction; used by `--selftest`.
    ///
    /// Port of `TrayIcon::SelfTest`.
    pub fn self_test(&self, owner: HWND, icon: HICON) -> bool {
        if owner.0.is_null() || icon.0.is_null() {
            return false;
        }

        let mut data = NOTIFYICONDATAW::default();
        fill_common(&mut data, owner, icon, "SuperCopy self-test");
        data.uID = SELF_TEST_ICON_ID;

        let add_ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() };
        if !add_ok {
            return false;
        }

        let mut ok = true;
        data.uFlags = NIF_ICON | NIF_TIP;
        data.szTip = encode_fixed_utf16("SuperCopy self-test update");
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() } == false {
            ok = false;
        }

        if unsafe { Shell_NotifyIconW(NIM_DELETE, &data).as_bool() } == false {
            ok = false;
        }

        ok
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

impl Default for TrayIcon {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Encodes UTF-8 into a fixed-length NUL-terminated UTF-16 array by value so assigning into
/// `#[repr(C, packed(1))]` Win32 structs (`NOTIFYICONDATAW` on 32-bit `i686`) never creates an
/// unaligned `&mut [u16]` reference.
fn encode_fixed_utf16<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    let max_len = N.saturating_sub(1);
    for (dst, u) in out.iter_mut().take(max_len).zip(text.encode_utf16()) {
        *dst = u;
    }
    out
}

fn fill_common(data: &mut NOTIFYICONDATAW, owner: HWND, icon: HICON, tooltip: &str) {
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = owner;
    data.uID = ICON_ID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY_MESSAGE;
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    data.hIcon = icon;
    data.szTip = encode_fixed_utf16(tooltip);
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_and_command_ids() {
        assert_eq!(TRAY_MESSAGE, WM_APP + 20);
        assert_eq!(ICON_ID, 1);
        assert_eq!(TrayMenuCommand::Open.as_u32(), 1);
        assert_eq!(TrayMenuCommand::PauseResume.as_u32(), 2);
        assert_eq!(TrayMenuCommand::Cancel.as_u32(), 3);
        assert_eq!(TrayMenuCommand::Settings.as_u32(), 4);
        assert_eq!(TrayMenuCommand::Exit.as_u32(), 5);
        assert_eq!(TrayMenuCommand::CheckUpdates.as_u32(), 6);
    }

    #[test]
    fn balloon_flags_always_silent() {
        let info_flags = TrayIcon::balloon_info_flags(false);
        assert_eq!(
            info_flags & NIIF_NOSOUND.0,
            NIIF_NOSOUND.0,
            "info must have NIIF_NOSOUND"
        );
        assert_eq!(info_flags & NIIF_INFO.0, NIIF_INFO.0);

        let warn_flags = TrayIcon::balloon_info_flags(true);
        assert_eq!(
            warn_flags & NIIF_NOSOUND.0,
            NIIF_NOSOUND.0,
            "warn must have NIIF_NOSOUND"
        );
        assert_eq!(warn_flags & NIIF_WARNING.0, NIIF_WARNING.0);
    }

    #[test]
    fn initial_state_and_invalidation() {
        let mut tray = TrayIcon::new();
        assert!(!tray.is_added());

        tray.invalidate();
        assert!(!tray.is_added());

        // Null owner / null icon self_test fails gracefully
        assert!(!tray.self_test(HWND::default(), HICON::default()));
    }

    #[test]
    fn tooltip_copy_truncation() {
        let mut buf = [0u16; 128];
        let long_str = "a".repeat(200);
        copy_to_slice(&mut buf, &long_str);

        // 127 chars + null
        assert_eq!(buf[127], 0);
        assert_eq!(buf[0], 'a' as u16);
        assert_eq!(buf[126], 'a' as u16);
    }
}
