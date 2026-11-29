//! Integration test: Notification tray balloon flags
//! Port of `tests/test_tray.cpp`.

use supercopy::platform::tray::TrayIcon;
use windows::Win32::UI::Shell::{NIIF_INFO, NIIF_NOSOUND, NIIF_WARNING};

#[test]
fn tray_balloons_are_always_silent() {
    // DESIGN section 21: no sounds. Every balloon must carry NIIF_NOSOUND.
    let info = TrayIcon::balloon_info_flags(false);
    let warning = TrayIcon::balloon_info_flags(true);

    assert_ne!(info & NIIF_NOSOUND.0, 0);
    assert_ne!(warning & NIIF_NOSOUND.0, 0);
    assert_ne!(info & NIIF_INFO.0, 0);
    assert_ne!(warning & NIIF_WARNING.0, 0);
    assert_eq!(info & NIIF_WARNING.0, 0);
}
