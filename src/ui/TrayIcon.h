#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <shellapi.h>

#include <string>

namespace supercopy {
namespace ui {

// Shell notification-area icon (DESIGN.md section 11).
//
// The owner window receives TrayIcon::kTrayMessage with lParam = the shell mouse message
// (WM_LBUTTONUP / WM_LBUTTONDBLCLK / WM_RBUTTONUP ...). The UI thread calls ShowContextMenu()
// to display the Open / Pause-Resume / Cancel / Settings / Exit menu.
class TrayIcon {
public:
    static constexpr UINT kTrayMessage = WM_APP + 20;
    static constexpr UINT kIconId = 1;

    enum MenuCommand : UINT {
        kMenuOpen = 1,
        kMenuPauseResume = 2,
        kMenuCancel = 3,
        kMenuSettings = 4,
        kMenuExit = 5,
        kMenuCheckUpdates = 6
    };

    TrayIcon() = default;
    ~TrayIcon();
    TrayIcon(const TrayIcon&) = delete;
    TrayIcon& operator=(const TrayIcon&) = delete;

    bool Add(HWND owner, HICON icon, const std::wstring& tooltip);
    bool Update(HICON icon, const std::wstring& tooltip);
    void Remove();
    bool IsAdded() const { return m_added; }

    // Forces the next Add() to issue a real NIM_ADD. Explorer restarts remove the icon from the
    // notification area without telling the app, so TaskbarCreated uses this (PH2-1).
    void Invalidate() { m_added = false; }
    bool ReAdd(HWND owner, HICON icon, const std::wstring& tooltip);

    // Every balloon is silent: NIIF_NOSOUND is always set (enforced by --selftest/unit test).
    static DWORD BalloonInfoFlags(bool warning) {
        return NIIF_NOSOUND | (warning ? NIIF_WARNING : NIIF_INFO);
    }

    // Silent balloon notification (never plays a sound; the app is visual-only).
    bool ShowBalloon(const std::wstring& title, const std::wstring& text, bool warning) const;

    // Returns the selected command id, 0 when the menu was dismissed.
    UINT ShowContextMenu(HWND owner, bool running, bool paused) const;

    // Proves Shell_NotifyIconW integration (add/update/delete of a separate icon id) without any
    // user interaction; used by --selftest.
    bool SelfTest(HWND owner, HICON icon) const;

private:
    NOTIFYICONDATAW m_data{};
    bool m_added = false;
};

} // namespace ui
} // namespace supercopy
