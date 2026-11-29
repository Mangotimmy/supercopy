#include "TrayIcon.h"

#include <cwchar>

namespace supercopy {
namespace ui {

namespace {

constexpr UINT kSelfTestIconId = 0x5E1F; // unlikely to collide with the real icon
constexpr size_t kMaxTooltipChars = 127; // NOTIFYICONDATAW::szTip is 128 including NUL

void CopyTooltip(wchar_t (&destination)[128], const std::wstring& tooltip) {
    const size_t length = tooltip.size() < kMaxTooltipChars ? tooltip.size() : kMaxTooltipChars;
    if (length > 0) {
        wmemcpy(destination, tooltip.c_str(), length);
    }
    destination[length] = L'\0';
}

void FillCommon(NOTIFYICONDATAW& data, HWND owner, HICON icon, const std::wstring& tooltip) {
    data.cbSize = sizeof(NOTIFYICONDATAW);
    data.hWnd = owner;
    data.uID = TrayIcon::kIconId;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TrayIcon::kTrayMessage;
    data.uVersion = NOTIFYICON_VERSION_4;
    data.hIcon = icon;
    CopyTooltip(data.szTip, tooltip);
}

} // namespace

TrayIcon::~TrayIcon() {
    Remove();
}

bool TrayIcon::Add(HWND owner, HICON icon, const std::wstring& tooltip) {
    if (m_added) {
        // Re-registration must be a real NIM_ADD (PH2-1), so drop the stale registration first.
        (void)Shell_NotifyIconW(NIM_DELETE, &m_data);
        m_added = false;
    }
    FillCommon(m_data, owner, icon, tooltip);
    // Legacy (version 0) callback semantics: lParam carries the raw shell mouse message, which
    // is what WndProc's tray handler expects.
    if (Shell_NotifyIconW(NIM_ADD, &m_data) == FALSE) {
        return false;
    }
    m_added = true;
    return true;
}

bool TrayIcon::ReAdd(HWND owner, HICON icon, const std::wstring& tooltip) {
    // The shell dropped every icon (Explorer restarted): forget our state and NIM_ADD again.
    Invalidate();
    return Add(owner, icon, tooltip);
}

bool TrayIcon::Update(HICON icon, const std::wstring& tooltip) {
    if (!m_added) {
        return false;
    }
    m_data.uFlags = NIF_ICON | NIF_TIP;
    m_data.hIcon = icon;
    CopyTooltip(m_data.szTip, tooltip);
    return Shell_NotifyIconW(NIM_MODIFY, &m_data) != FALSE;
}

void TrayIcon::Remove() {
    if (!m_added) {
        return;
    }
    (void)Shell_NotifyIconW(NIM_DELETE, &m_data);
    m_added = false;
}

bool TrayIcon::ShowBalloon(const std::wstring& title, const std::wstring& text,
                            bool warning) const {
    if (!m_added) {
        return false;
    }
    NOTIFYICONDATAW data = m_data;
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = BalloonInfoFlags(warning);
    const size_t titleLength = title.size() < 63 ? title.size() : 63;
    const size_t textLength = text.size() < 255 ? text.size() : 255;
    wmemcpy(data.szInfoTitle, title.c_str(), titleLength);
    data.szInfoTitle[titleLength] = L'\0';
    wmemcpy(data.szInfo, text.c_str(), textLength);
    data.szInfo[textLength] = L'\0';
    return Shell_NotifyIconW(NIM_MODIFY, &data) != FALSE;
}

// Design contract 02 section 3.12: a native popup menu with OS metrics, no custom draw and no
// icons. The labels, order and command ids below are unchanged; the tray deliberately inherits
// the system visual style instead of re-implementing the menu in Direct2D.
UINT TrayIcon::ShowContextMenu(HWND owner, bool running, bool paused) const {
    HMENU menu = CreatePopupMenu();
    if (menu == nullptr) {
        return 0;
    }
    AppendMenuW(menu, MF_STRING, kMenuOpen, L"Open SuperCopy");
    SetMenuDefaultItem(menu, kMenuOpen, FALSE);
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING | (running ? MF_ENABLED : MF_GRAYED), kMenuPauseResume,
                paused ? L"Resume" : L"Pause");
    AppendMenuW(menu, MF_STRING | (running ? MF_ENABLED : MF_GRAYED), kMenuCancel, L"Cancel");
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING, kMenuSettings, L"Settings...");
    AppendMenuW(menu, MF_STRING, kMenuCheckUpdates, L"Check for Updates...");
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING, kMenuExit, L"Exit");

    POINT cursor{};
    GetCursorPos(&cursor);
    SetForegroundWindow(owner);
    const UINT command = static_cast<UINT>(
        TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, cursor.x, cursor.y, 0,
                       owner, nullptr));
    DestroyMenu(menu);
    // Classic shell workaround: the menu can stay visible without draining this message.
    PostMessageW(owner, WM_NULL, 0, 0);
    return command;
}

bool TrayIcon::SelfTest(HWND owner, HICON icon) const {
    if (owner == nullptr || icon == nullptr) {
        return false;
    }
    NOTIFYICONDATAW data{};
    FillCommon(data, owner, icon, L"SuperCopy self-test");
    data.uID = kSelfTestIconId;
    if (Shell_NotifyIconW(NIM_ADD, &data) == FALSE) {
        return false;
    }
    bool ok = true;
    data.uFlags = NIF_ICON | NIF_TIP;
    CopyTooltip(data.szTip, L"SuperCopy self-test update");
    if (Shell_NotifyIconW(NIM_MODIFY, &data) == FALSE) {
        ok = false;
    }
    if (Shell_NotifyIconW(NIM_DELETE, &data) == FALSE) {
        ok = false;
    }
    return ok;
}

} // namespace ui
} // namespace supercopy
