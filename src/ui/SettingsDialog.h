#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>

#include "core/Settings.h"

namespace supercopy {
namespace ui {

// Modal, native Win32 settings window (design contract 02 section 3.11, adapted from FastCopy
// Main Settings 2333): left navigation + scrollable page host + pinned footer. Native controls,
// control IDs, validation, Save/Cancel/Restore-defaults semantics and persisted fields are
// unchanged; only typography, spacing, grouping and colors follow the token system.
//
// Residual native-control difference (design contract 02 section 8.3, accepted for v1): push
// buttons, combo boxes, check boxes and the page scrollbar keep the OS theme and metrics. The
// token system drives layout, typography, backgrounds, section headers and the owner-drawn
// navigation list; this dialog is deliberately not rewritten in Direct2D.
//
// parentDpi is optional (0 = resolve from the owner) so the existing MainWindow call keeps
// compiling. Returns true only when the user saved; the caller persists the settings.
class SettingsDialog {
public:
    static bool Show(HWND owner, HINSTANCE instance, Settings& settings, UINT parentDpi = 0);
};

} // namespace ui
} // namespace supercopy
