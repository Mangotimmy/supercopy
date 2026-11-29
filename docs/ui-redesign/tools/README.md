# UI Redesign Verification and Archaeology Tools

This directory contains standalone tools and harnesses used for UI archaeology, offline Direct2D verification rendering, layout asserting, and native dialog inspection. None of these tools modify product source or build logic.

---

## 1. FastCopy Resource Extractor

`extract_fc_resources.py` reads the shipped `FastCopy.exe` PE resources and writes a machine-readable dump.

- **Requirements**: Windows, Python 3.10+, pefile (`pip install pefile`).
- **Input**: `FastCopy\FastCopy.exe` (SHA-256: `EAD35F350F8DA6F43BC1D93F8CF72D5D1D0BBA47D2120087101FFDEAF21659D4`)
- **Run**:
  ```cmd
  python docs\ui-redesign\tools\extract_fc_resources.py
  ```
- **Outputs**:
  - `resources.json`: Full resource tree (menus, dialogs, string table, binary offsets).
  - `summary.txt`: Formatted human-readable dump.

---

## 2. Renderer Primitives Harness (`harness_renderer.cpp`)

Tests `Renderer.cpp` visual rendering across 41 cases at 96, 120, 144, 192 DPI (100%, 125%, 150%, 200%), exercises device loss, format caching, tabular figures, and captures offscreen D2D bitmaps via `ID2D1DCRenderTarget` / DIB section.

- **Compile**:
  ```cmd
  call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
  cl /EHsc /std:c++17 /W4 /DUNICODE /D_UNICODE /DNOMINMAX /D_WIN32_WINNT=0x0601 /DWINVER=0x0601 /DWIN32_LEAN_AND_MEAN /I src /I src/ui docs\ui-redesign\tools\harness_renderer.cpp src\ui\Renderer.cpp build\Release\supercopy_core.lib d2d1.lib dwrite.lib user32.lib gdi32.lib ole32.lib advapi32.lib shlwapi.lib bcrypt.lib /Fe:harness_renderer.exe
  ```
- **Run**:
  ```cmd
  harness_renderer.exe
  ```
- **Outputs**:
  Asserts all cases return `S_OK`, text formats cached, tabular figures active. Generates BMP captures in `%TEMP%\scui_harness\`.

---

## 3. Window Layout & Interaction Harness (`harness_layout.cpp`)

Tests `MainWindow.cpp` layout calculations, WM_DPICHANGED, WM_GETMINMAXINFO, native EDIT positioning, focus navigation, keyboard shortcuts, hit-testing, native tooltips, compact label insets, and offscreen rendering of full window states. Uses `wrapper_mainwindow.cpp` and `renderer_access.cpp` for test-only private inspection.

- **Compile**:
  ```cmd
  call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
  cl /EHsc /std:c++17 /W4 /DUNICODE /D_UNICODE /DNOMINMAX /D_WIN32_WINNT=0x0601 /DWINVER=0x0601 /DWIN32_LEAN_AND_MEAN /I src /I src/ui /Fe:harness_layout.exe docs\ui-redesign\tools\harness_layout.cpp docs\ui-redesign\tools\renderer_access.cpp docs\ui-redesign\tools\wrapper_mainwindow.cpp src\ui\Renderer.cpp src\ui\SettingsDialog.cpp src\ui\TrayIcon.cpp build\Release\supercopy_core.lib d2d1.lib dwrite.lib user32.lib gdi32.lib comctl32.lib shell32.lib ole32.lib oleaut32.lib shlwapi.lib advapi32.lib bcrypt.lib winhttp.lib /link /MANIFEST:EMBED /MANIFESTINPUT:src\app.manifest
  ```
- **Run**:
  ```cmd
  harness_layout.exe
  ```
- **Outputs**:
  Asserts all geometry matches 02 §4.2 and §4.5 at 1120x760, 880x620, compact 720x450/H=420, and tight 640x360. The t10 capture section builds each state from a fresh, coherent model (A1/A2/A2b/A3/A4/A5/A6/A7-A9/A10/A11/A12/A13/A17), asserts the 8-DIP strip margin and 36-DIP action margin at H=420 and H=360, asserts the 18-stop section 5.3 tab order, and toggles SPI_GETCLIENTAREAANIMATION to verify reduced motion. BMPs are written to `%TEMP%\scui_layout\`.

The offscreen Direct2D frame cannot paint native child HWNDs, so the harness composites the real destination EDIT pixels via `WM_PRINTCLIENT` at the EDIT's actual inset rect. All other pixels are real Renderer output; destination text is not fabricated.

---

## 4. Settings Dialog Layout & Contract Harness (`harness_settings.cpp`)

Compiles `SettingsDialog.cpp` directly with private helpers visible to assert region metrics, minimum sizes, work-area clamp formulas, control ID mappings, defaults, persistence roundtrips, and page scrolling at 96, 120, 144, 192 DPI.

- **Compile**:
  ```cmd
  call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
  cl /EHsc /std:c++17 /W4 /DUNICODE /D_UNICODE /DNOMINMAX /D_WIN32_WINNT=0x0601 /DWINVER=0x0601 /DWIN32_LEAN_AND_MEAN /I src /I src/ui docs\ui-redesign\tools\harness_settings.cpp build\Release\supercopy_core.lib user32.lib gdi32.lib comctl32.lib shell32.lib ole32.lib advapi32.lib shlwapi.lib bcrypt.lib /Fe:harness_settings.exe /link /MANIFEST:EMBED /MANIFESTINPUT:src\app.manifest
  ```
- **Run**:
  ```cmd
  harness_settings.exe
  ```
- **Outputs**:
  Asserts all dialog metrics, scroll ranges, and settings roundtrip fields. It also prints an explicit 96-DPI measurement (client 760x560, outer 776x599, nav/page/footer rects, minimum 640x420, themeActive/appThemed) for the case where no 96-DPI display is available. Compile it with the product manifest when checking native theming.

---

## 5. Live Settings Dialog Probe & Capture (`probe_settings.ps1` + `probe_settings_native.cpp`)

`probe_settings.ps1` compiles `probe_settings_native.cpp` with the product manifest (Per-Monitor-V2 + Common Controls v6), launches the real `SuperCopy.exe --settings-dialog`, and lets the native probe:
- assert PMv2 awareness before any window work (awareness=2, contexts equal);
- read the true monitor DPI (192 on this host) and assert `IsThemeActive`, `IsAppThemed` and a themed Save button;
- navigate to Advanced (page 5), resize the real dialog to 640x420, 648x420 and 820x600 DIP clients, and capture the **full window** (title bar, close, right/bottom frame, pinned footer) with `PrintWindow`;
- write raw measurements to `docs/ui-redesign/evidence/settings_pmv2_measurements.txt` and PNGs to `docs/ui-redesign/screenshots/`.

The script also compiles/runs `harness_settings.cpp` with the manifest and appends its explicit 96-DPI measurement to the same evidence file.

- **Run**:
  ```powershell
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File docs\ui-redesign\tools\probe_settings.ps1
  ```
- **Outputs**:
  `settings_200pct_760x560_page0.png`, `settings_min_640x420_page5.png`, `a15_settings_real_648x420.png`, `a16_settings_real_resize_820x600.png`, and the measurements file. No 96-DPI display is available, so A14 additionally relies on the 96-DPI harness measurement rather than a visual 100% screenshot.
