# SuperCopy — Plan Stage 1: Sub-Windows UI & Theme Modernization

## 1. Overview & Problem Statement
Currently, secondary dialogs in SuperCopy—specifically the **Job Management Dialog** (`src/ui/job_dialog.rs`) and **Settings Dialog** (`src/ui/settings_dialog.rs`)—do not match the main window's modern Fluent Direct2D styling:

1. **Job Management Dialog (`src/ui/job_dialog.rs`)**:
   - **Archaic Typography**: Child controls are never sent `WM_SETFONT`, defaulting to the Windows 95 bitmap system font (`MS Sans Serif`), resulting in coarse text.
   - **Severe Text Clipping**:
     - `Load into SuperCopy` clips to `.oad into SuperCop`
     - `Add to Task Scheduler` clips to `dd to Task Schedule`
     - `(HH:MM format for Task Scheduler)` clips to `(HH:MM format for`
     - Label typo: `Reqistered Jobs:` instead of `Registered Jobs:`
   - **Theme Discrepancy & Lack of Dark Mode**:
     - Background is hardcoded to Windows `COLOR_BTNFACE` (harsh grey) with raw white edit boxes, contrasting sharply with the main window's dark theme.
     - Window title bar lacks DWM dark mode attribute (`DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE)`).
     - Missing control color reflection handlers: `WM_CTLCOLORSTATIC`, `WM_CTLCOLOREDIT`, `WM_CTLCOLORLISTBOX`, and `WM_CTLCOLORBTN`.
   - **Hardcoded English**: Does not utilize the localization engine `t(...)` from `crate::ui::i18n`.

2. **Settings Dialog (`src/ui/settings_dialog.rs`)**:
   - Palette initialization in `rebuild_brushes` only instantiates light-mode tokens (`theme::K_CANVAS`, `theme::K_SURFACE`, etc.).
   - Does not synchronize with the main window's active theme mode (`ThemeMode::Dark` / `ThemeMode::System`).
   - Title bar remains in light mode even when dark mode is enabled.

---

## 2. Technical Architecture & Design

### 2.1 Theme & Color Token Propagation
Both dialogs will integrate with `crate::ui::theme`:
- Detect the active theme from the parent window (`is_dark: bool`).
- When `is_dark == true`:
  - Palette: `theme::make_dark_palette()`
  - Canvas Background: `theme::dark::K_CANVAS` (`#202020`)
  - Surface Background: `theme::dark::K_SURFACE` (`#2B2B2B`)
  - Input/Sunken Background: `theme::dark::K_SURFACE_SUNKEN` (`#1F1F1F`)
  - Text Primary: `theme::dark::K_TEXT_PRIMARY` (`#FFFFFF`)
  - Text Secondary: `theme::dark::K_TEXT_SECONDARY` (`#AAAAAA`)
  - Subtle Border: `theme::dark::K_BORDER_SUBTLE` (`#383838`)
  - Accent / Focus: `theme::dark::K_ACCENT` (`#60CDFF`)
- When `is_dark == false`:
  - Palette: `theme::make_light_palette()`
  - Canvas Background: `theme::K_CANVAS` (`#F3F3F3`)
  - Surface Background: `theme::K_SURFACE` (`#FFFFFF`)
  - Input/Sunken Background: `theme::K_SURFACE_SUNKEN` (`#F9F9F9`)
  - Text Primary: `theme::K_TEXT_PRIMARY` (`#1B1B1B`)
  - Text Secondary: `theme::K_TEXT_SECONDARY` (`#5C5C5C`)
- **DWM Title Bar**:
  Invoke `update_window_dark_mode(hwnd, is_dark)` to apply DWM attributes 20 & 19 (`DWMWA_USE_IMMERSIVE_DARK_MODE`).

```
+-------------------------------------------------------+
|                      MainWindow                       |
|   (holds ThemeMode: System / Light / Dark & DPI)       |
+---------------------------+---------------------------+
                            |
        +-------------------+-------------------+
        |                                       |
        v                                       v
+-----------------------+           +-----------------------+
|  JobManagementDialog  |           |     SettingsDialog    |
|   - is_dark, dpi      |           |   - is_dark, dpi      |
|   - Segoe UI Font     |           |   - Segoe UI Font     |
|   - 660x500 DIP       |           |   - 760x560 DIP       |
|   - Fluent Dark/Light |           |   - Fluent Dark/Light |
|   - i18n Localized    |           |   - i18n Localized    |
+-----------------------+           +-----------------------+
```

### 2.2 Typography & DPI Scaling
- Query DPI from the parent window or via `GetDpiForWindow(hwnd)`.
- Create a modern `Segoe UI` font via `CreateFontW`:
  - `lfHeight = -MulDiv(14, dpi, 72)` (or scaled body DIP)
  - `lfWeight = FW_NORMAL` (and `FW_SEMIBOLD` for headers)
  - `lfFaceName = "Segoe UI"`
- Propagate font handle `HFONT` to every child control via `SendMessageW(ctrl, WM_SETFONT, WPARAM(font), LPARAM(1))`.

### 2.3 JobDialog Layout & Coordinate Geometry
To eliminate text truncation and provide comfortable margins:
- Dialog Client Size: `660 x 500` DIP (scaled by DPI).
- **Left Column (Job List)**:
  - Header: `x=20`, `y=16`, `w=200`, `h=20` DIP (`t("job.registered")`)
  - ListBox: `x=20`, `y=40`, `w=200`, `h=390` DIP
- **Right Column (Form & Actions)**:
  - Label Column: `x=240`, `w=90` DIP
  - Edit/Combo Fields: `x=335`, `w=295` DIP, `h=26` DIP
  - Rows:
    - Job Name: `y=40`
    - Source: `y=76`
    - DestDir: `y=112`
    - Mode: `y=148`
    - Daily Time: `y=184`, Edit `w=100`, Hint `x=445`, `w=185` (`t("job.time_hint")`)
  - Action Buttons (2x2 Grid):
    - Row 1 (`y=230`):
      - `Register / Save Job`: `x=240`, `w=185`, `h=32`
      - `Load into SuperCopy`: `x=445`, `w=185`, `h=32`
    - Row 2 (`y=274`):
      - `Delete Job`: `x=240`, `w=185`, `h=32`
      - `Add to Task Scheduler`: `x=445`, `w=185`, `h=32`
  - Status Text / Result Area: `x=240`, `y=320`, `w=390`, `h=60`
  - Footer Close Button: `x=520`, `y=440`, `w=110`, `h=32`

---

## 3. Implementation Steps

### Phase 1: `JobDialog` Overhaul (`src/ui/job_dialog.rs`)
1. Extend `JobDialogState` with:
   - `dark: bool`, `dpi: u32`
   - GDI Brushes: `canvas_brush`, `surface_brush`, `sunken_brush`, `border_brush`
   - Font handle: `font: HFONT`
2. In `show_job_dialog`:
   - Accept `is_dark: bool, dpi: u32`.
   - Update window class background brush to `canvas_brush`.
   - Call `update_window_dark_mode(hwnd, is_dark)`.
3. In `init_controls`:
   - Apply the anti-clipping coordinate layout (`660 x 500` DIP).
   - Use `t(...)` for all static labels and button titles.
   - Send `WM_SETFONT` to all child controls.
4. In `job_dlg_proc`:
   - Handle `WM_CTLCOLORSTATIC`: set text color, background mode, and return `surface_brush`.
   - Handle `WM_CTLCOLOREDIT` & `WM_CTLCOLORLISTBOX`: set text color, background mode, and return `sunken_brush`.
   - Handle `WM_CTLCOLORBTN`: return `surface_brush`.
   - Handle `WM_NCDESTROY`: delete created GDI brushes and font handles cleanly.

### Phase 2: `SettingsDialog` Dark Theme Synchronization (`src/ui/settings_dialog.rs`)
1. Update `SettingsDialog::show` to accept `dark: bool`.
2. Store `dark: bool` in `DialogContext`.
3. In `rebuild_brushes(context)`:
   - Select `theme::make_dark_palette()` when `context.dark == true`.
   - Create solid brushes from dark palette tokens (`dark::K_CANVAS`, `dark::K_SURFACE`, `dark::K_TEXT_PRIMARY`, etc.).
   - Invoke `update_window_dark_mode(context.hwnd, context.dark)`.

### Phase 3: MainWindow Connection (`src/ui/main_window/mod.rs`)
1. In `open_job_dialog()`:
   - Calculate `is_dark`: `match self.theme_mode { ThemeMode::System => is_system_dark_mode(), ThemeMode::Dark => true, ThemeMode::Light => false }`.
   - Call `show_job_dialog(self.hwnd, &sources, &dest, mode, is_dark, self.dpi)`.
2. In `open_settings()`:
   - Calculate `is_dark` and pass to `SettingsDialog::show(self.hwnd, self.instance, &mut updated, self.dpi, is_dark)`.

---

## 4. Verification & Validation Checklist

- [ ] **Compilation**: `cargo check --release` succeeds with zero errors or warnings.
- [ ] **Test Regression**: `cargo test --release` passes all 126 existing test cases.
- [ ] **Release Packaging**: `cargo build --release` produces `dist/SuperCopy.exe`.
- [ ] **Dark Mode Self-Test**:
  - Open `SuperCopy.exe` with Dark theme active.
  - Press `Ctrl+J` (Job Management): verify dark title bar, dark theme background, modern Segoe UI typography, perfectly fitted button texts, and clear status text.
  - Press `Ctrl+,` (Settings): verify dark title bar and matching dark surface.
- [ ] **Light Mode Check**: Switch to Light mode, open sub-windows, and verify Fluent light styling.
- [ ] **Language Switching**: Switch across all 6 languages (`en`, `zh-tw`, `zh-hk`, `cn`, `ja`, `de`) and verify sub-windows localize dynamically without clipping.
