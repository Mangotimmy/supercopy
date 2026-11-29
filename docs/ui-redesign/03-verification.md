# SuperCopy UI Redesign — Verification Report (t10 evidence repair)

- **Date**: 2026-10-21
- **Subject**: SuperCopy UI redesign against docs/ui-redesign/02-design-system.md, after the t7 review findings DR-1..DR-6.
- **Status**: Evidence repaired and reproducible. Two platform limitations remain explicit below (no 96-DPI display; system high contrast not enabled). t11 should judge those two limitations, not the previous cropped/virtualized artifacts.

---

## 1. Environment

| Attribute | Observed value |
|---|---|
| Operating system | Windows 11 Insider build 26300, x64 |
| Physical display | 1440 x 900 px |
| Monitor DPI | **192 (200%)** — confirmed by the PMv2 probe and GetDpiForWindow |
| Work area | 1440 x 900 px = 720 x 450 DIP |
| 96-DPI display | **Not available on this host.** 100% geometry is measured by the settings harness; see 5.1. |
| Toolchain | MSVC 19.44.35207, Windows SDK 10.0.26100.0, CMake/MSBuild Release |
| Settings evidence | Live PMv2 native probe (tools/probe_settings_native.cpp), true monitor DPI, full window |
| Main-window evidence | Real MainWindow/Renderer offscreen D2D frames; destination value composited from the real native EDIT child |

The previous report's "Host System DPI 96" line was wrong. The host is 200%, which is why the old a14/a15/a16 images were DPI-virtualized and cropped.

---

## 2. Build, tests and self-test

### 2.1 build.ps1
- **Command**: powershell -NoProfile -ExecutionPolicy Bypass -File .\build.ps1
- **Exit code**: 0
- CMake configure + MSBuild Release succeeded for SuperCopy, supercopy_core and tests; no product compiler warnings.
- CoreTests 1/1 passed inside build.ps1; dist\SuperCopy.exe packaged (0.57 MB).

### 2.2 ctest
- **Command**: ctest --test-dir build -C Release --output-on-failure
- **Exit code**: 0; 1/1 Test #1 CoreTests ... Passed (100%).

### 2.3 Release self-test and negative/transfer variants
- build\Release\SuperCopy.exe --selftest → exit **0**
- --selftest --fail-render → exit **1**
- --selftest --copy-src/--copy-dst → exit **0**
- --selftest --move → exit **0**
No lingering SuperCopy process after the runs.

---

## 3. Evidence methods (what changed in t10)

### 3.1 Main-window captures are coherent harness renders, not live screen photos
The captures in screenshots/a1..a13/a17 are produced by tools/harness_layout.cpp:
- It links the real MainWindow.cpp, Renderer.cpp, SettingsDialog.cpp and Theme.h with a test-only access wrapper.
- RenderFrameToDib renders the real Renderer into an offscreen Direct2D DIB at the requested DPI.
- The destination field is a native EDIT child. Because an offscreen D2D DIB cannot paint child HWNDs, the harness composites the **real EDIT pixels** via WM_PRINTCLIENT at the EDIT's actual inset rect (CompositeNativeEdit). All other pixels are the real renderer output; no text or state is fabricated.
- Every capture starts from a fresh coherent state model (ResetRuntimeState, AddStandardEntries, SetDestinationForCapture); runtime-state shots are separate from static row samples.

### 3.2 Settings captures are genuinely PMv2 and full-window
tools/probe_settings.ps1 now compiles and runs tools/probe_settings_native.cpp with the product manifest (/MANIFEST:EMBED /MANIFESTINPUT:src/app.manifest, Per-Monitor-V2 + comctl32 v6). The native probe:
- asserts GetThreadDpiAwarenessContext equals PMv2 (awareness 2, per_monitor_v2=1);
- reads the true dialog DPI (192) and captures the **full window** with PrintWindow, including title bar, close button, right/bottom frame and footer;
- asserts IsThemeActive()=1, IsAppThemed()=1, GetWindowTheme(save)=non-null, GetSystemMenu(dialog)!=nullptr, and visible Restore/Save/Cancel;
- measures client/outer sizes and nav/page/footer rects in pixels and DIPs;
- saves four full-window BMPs, converted to PNG in screenshots/.

Measurements are stored in evidence/settings_pmv2_measurements.txt.

### 3.3 96-DPI measurement (no 96-DPI display)
tools/harness_settings.cpp is compiled with the product manifest and prints an explicit 96-DPI measurement:
- PMv2 awareness confirmed (pmv2=1), client 760x560, outer 776x599;
- nav (16,16,200x488), page (232,16,512x488), footer (16,512,728x32);
- minimum client 640x420, minimum outer 656x459;
- themeActive=1, appThemed=1.

It also asserts the same region metrics at 96/120/144/192 and the dialog round-trip/validation behavior. This is the explicit 100% measurement required by DR-1; it is not a visual 100% screenshot (impossible without a 96-DPI display).

### 3.4 Reduced motion is harness/code-verified
tools/harness_layout.cpp now toggles SPI_SETCLIENTAREAANIMATION and calls RefreshAccessibilitySettings:
- animation enabled → StartMotion sets m_motionActive=true;
- animation disabled → refresh kills the timer (m_motionActive=false) and m_displayProgress snaps exactly to the target (0.50);
- calling StartMotion while reduced motion is on also snaps immediately and does not set the timer;
- the original system value is restored (this host originally had client-area animation disabled; the capture is **not** used for A18).

A18 is therefore not a screenshot claim; it is a harness/code claim.

### 3.5 A10 real 720x420 layout
The harness renders the real 720x420 DIP client at 200% (1440x840 BMP), not a crop of the 720x450 render. Assertions:
- actionStrip.bottom == 420 - 8 = 412 (8-DIP strip margin);
- actionCopy.bottom == 420 - 36 = 384 (36-DIP action margin);
- action height 32 DIP; actions inside the strip.
The old 1440x840 crop was deleted; the new file is the actual H=420 render.

### 3.6 t12 destination gating and field focus (DR-7/DR-8)
- Both canStart computations require a non-empty destination, !m_destinationInvalid and an empty m_destinationError: the hit/activation gate and the UiModel used by drawing/focus.
- BuildFocusOrder omits Copy/Move for an invalid destination; StartOperation has an additional guard and returns before any engine start.
- Renderer draws the standard 2-DIP focusOuter + 1-DIP focusInner ring when Destination is focused, in addition to the danger border for invalid or the accent border for valid, so focused-invalid is distinct from unfocused-invalid.
- Harness A12: invalid canStart=0, copyHit=0, moveHit=0, focusCount=16, copyFocus=0, moveFocus=0, started=0; valid focus count=18; A2 prints canStart=1.

---

## 4. Checklist status

| ID | Criterion | Status | Evidence |
|---|---|---|---|
| **A1** | 1120x760, empty | **PASS** | a1_1120_empty.png; model assertion prints state='Ready' detail='No items' canStart=0; Copy/Move disabled; empty state visible. |
| **A2** | 1120x760, 3 items incl. long path | **PASS** | a2_1120_rows.png; 3 rows, exactly 1 selected, summary "1 selected · 1.1 GB of 2.2 GB", valid destination text visible, Copy/Move enabled, state Ready, all rows Pending. |
| **A2b** | Disabled destination state (separate) | **PASS** | a2b_1120_no_destination.png; identical rows, empty destination, Copy/Move disabled, state Ready. |
| **A3** | 1120x760 running | **PASS** | a3_1120_running.png; state Copying, 8 rows Done/Copying/Pending, detail "2.9 GB / 7.8 GB · 320 MB/s · 12 s remaining · 3/8 files", Pause + Cancel, Copy/Move hidden. |
| **A4** | 1120x760 paused | **PASS** | a4_1120_paused.png; state Paused, Resume + Cancel, Copy/Move hidden. |
| **A5** | 1120x760 completed with errors | **PASS** | a5_1120_completed_errors.png; state "Completed with 1 error", detail "3/3 files · 3.4 GB · 00:42", rows Done/Done/Failed (danger), no speed/ETA, Copy/Move enabled. |
| **A6** | 880x620, 8 rows | **PASS** | a6_880_rows.png; 8 Pending rows visible, one selected, valid destination, exact §4.2 regions asserted by the harness. |
| **A7** | 125% | **PASS (harness 120 DPI)** | a7_1120_rows_125pct.png 1400x950, rendered by the real Renderer at 120 DPI with the same coherent model; composited destination; not a live 125% monitor (host is 200%). |
| **A8** | 150% | **PASS (harness 144 DPI)** | a8_1120_rows_150pct.png 1680x1140, same method. |
| **A9** | 200% | **PASS (harness 192 DPI)** | a9_1120_rows_200pct.png 2240x1520, same method; host is truly 200%. |
| **A10** | 200% compact ~720x420 | **PASS** | a10_720x420_workarea_clamped.png 1440x840 is a true H=420 client render; assertions in 3.5. a10_720_compact_rows.png / a10_720_compact_empty.png are 720x450 at 200%. |
| **A11** | Tight 640x360 | **PASS** | a11_640_tight_rows.png 1280x720; 8-DIP strip and 36-DIP action margins asserted. |
| **A12** | Keyboard/Tab and focus | **PASS** | a12_focus_dest_invalid.png (focused invalid: 2-DIP danger field border + 2-DIP focusOuter/1-DIP focusInner ring; Copy/Move disabled) and a12_focus_dest_valid.png (focused valid: 2-DIP accent field border + ring). Harness asserts invalid canStart=false, Copy/Move not hit-tested, no Copy/Move focus stops, and StartOperation blocked; valid state prints canStart=1. Exact 18-stop §5.3 order: Add Files, Add Folder, Remove, Clear, Source, Destination, Browse, Mode, Policy, Verify, Timestamps, Attributes, ACL, Workers−, Workers+, List, Copy, Move; Destination is immediately before Browse. Invalid state has 16 focus stops. |
| **A13** | Hover/pressed/disabled/selected | **PASS (component sample)** | a13_button_states.png coherent Ready model with hover Remove, pressed Clear, focused Verify, one selected Pending row, enabled Copy/Move. Disabled actions are separately shown in A2b. |
| **A14** | Settings 760x560, 100% | **PASS via PMv2 harness measurement (no 100% visual)** | No 96-DPI display exists. 96-DPI measurement: client 760x560, outer 776x599, nav/page/footer exact, themeActive/appThemed=1. Live full 200% default window: settings_200pct_760x560_page0.png / a14_settings_200pct_760x560.png (1546x1191, title/close/right/bottom/footer visible). |
| **A15** | Settings 648x420 at 200% / clamp | **PASS** | a15_settings_real_648x420.png (1322x911 full window, client 1296x840 = 648x420 DIP); also settings_min_640x420_page5.png (1306x911, client 1280x840 = 640x420 DIP) on page Advanced. Footer pinned; nav 180. |
| **A16** | Settings resize small/large | **PASS** | a16_settings_real_resize_820x600.png (1666x1271 full window, client 1640x1200 = 820x600 DIP); real WS_THICKFRAME resize; footer pinned. |
| **A17** | High contrast | **CODE/FLAG-VERIFIED, not system-HC visual** | a17_1120_highcontrast_flag.png is a coherent custom high-contrast flag render; the host system HC palette was not enabled. Renderer maps canvas/text/border/accent/selection to GetSysColor when high-contrast is active, but this report does not claim a live system-HC screenshot. |
| **A18** | Reduced motion | **PASS (harness/code)** | Toggle SPI_GETCLIENTAREAANIMATION test in 3.4: timer not active/killed and progress snaps to 0.50; no dark-mode image is used. |
| **A19** | Provenance | **PASS** | Reference labels unchanged: FastCopy 5.12 binaries vs Explorer external references (§6). |
| **A20** | No new assets | **PASS** | No new image/font/DLL; system Segoe UI/Variable Text; static CRT; Win7 target; 0.57 MB executable. |

---

## 5. Settings evidence details (DR-1)

### 5.1 Live PMv2 probe output
evidence/settings_pmv2_measurements.txt records:
- probe awareness=2 per_monitor_v2=1
- dpi=192 themeActive=1 appThemed=1 saveWindowTheme=1
- default: client 1520x1120 px = 760x560 DIP; outer 1546x1191 px
- minimum: client 1280x840 = 640x420 DIP; outer 1306x911; page5
- 648x420: client 1296x840; outer 1322x911; page5
- 820x600: client 1640x1200; outer 1666x1271; page5
- final: footerVisible=1, sysmenu=1
- native theming asserted; capture files are full windows.

### 5.2 Page/footer chrome (DR-5)
src/ui/SettingsDialog.cpp now parent-draws:
- the page host as a rounded surface card, radius 8 DIP (theme radius.lg equivalent), 1-DIP borderSubtle, token canvas/surface;
- the footer as a matching token surface card behind the pinned native Restore/Save/Cancel row.
Native controls remain on top; no control was rewritten in Direct2D. High-contrast uses COLOR_WINDOW/COLOR_WINDOWFRAME. This closes the "two design systems" gap rather than deferring it.

---

## 6. A10 / action geometry (DR-2)

True 720x420 DIP client at 200% (1440x840):
- actionStrip = 0,324 .. 720,412 → 8-DIP bottom margin.
- actionCopy/Move = y 352..384 (32 DIP tall) → 36-DIP bottom margin.
- Actions are inside the strip; no off-surface control.
The earlier 1440x840 file was a crop of the 720x450 render and was removed.

---

## 7. State-model matrix used for captures (DR-3)

| Capture | Entries / selection | Destination | Runtime state | Row states | Detail/actions |
|---|---|---|---|---|---|
| A1 | 0 | empty | Idle/Ready | none | "Ready" + "No items"; Copy/Move disabled |
| A2 | 3, 1 selected | valid | Idle/Ready | all Pending | summary matches 1 selected; Copy/Move enabled |
| A2b | 3, 1 selected | empty | Idle/Ready | all Pending | Copy/Move disabled |
| A3 | 8, 1 selected | valid | Running/Copying | Done, Copying, Done, Pending... | speed/ETA/files; Pause+Cancel |
| A4 | 8 | valid | Paused | same | Resume+Cancel |
| A5 | 3, 1 selected | valid | Completed, 1 failure | Done, Done, Failed | "Completed with 1 error"; no speed/ETA |
| A6 | 8, 1 selected | valid | Idle/Ready | all Pending | 8 visible rows |
| A7-A9 | 8, 1 selected | valid | Idle/Ready | all Pending | same model at 120/144/192 DPI |
| A10/A11 | 3, 1 selected | valid | Idle/Ready | all Pending | pinned strip at 420/360 |
| A12 | 3, 1 selected | invalid / valid | Idle/Ready | all Pending | focused field frame; tab order asserted |
| A13 | 3, 1 selected | valid | Idle/Ready | all Pending | hover/pressed/focus sample |
| A17 | 3, 1 selected | valid | Idle/Ready | all Pending | high-contrast flag sample |

---

## 8. Contrast and keyboard notes

The token contrast table from the original review still applies (17.22:1 primary text/surface, 6.69:1 secondary, 5.38:1 accent button, 13.13:1 selection, 5.66:1 danger, 3.95:1 control border). The source of truth is Theme.h; no token values changed in t10.

Tab order assertion output: 18 stops in the order listed in A12; idle empty-state order adds Empty Add Files/Empty Add Folder and omits List/Copy/Move. Ctrl+O is handled while running (harness SetKeyboardState test).

---

## 9. Artifact inventory (current)

docs/ui-redesign/screenshots/:
- a1_1120_empty.png 1120x760
- a2_1120_rows.png 1120x760
- a2b_1120_no_destination.png 1120x760
- a3_1120_running.png 1120x760
- a4_1120_paused.png 1120x760
- a5_1120_completed_errors.png 1120x760
- a6_880_rows.png 880x620
- a7_1120_rows_125pct.png 1400x950
- a8_1120_rows_150pct.png 1680x1140
- a9_1120_rows_200pct.png 2240x1520
- a10_720_compact_rows.png 1440x900 (720x450 @200%)
- a10_720x420_workarea_clamped.png 1440x840 (**true 720x420**)
- a10_720_compact_empty.png 1440x900
- a11_640_tight_rows.png 1280x720
- a12_focus_dest_invalid.png, a12_focus_dest_valid.png 1120x760
- a13_button_states.png 1120x760
- a17_1120_highcontrast_flag.png 1120x760 (flag path only)
- settings_200pct_760x560_page0.png, a14_settings_200pct_760x560.png 1546x1191
- settings_min_640x420_page5.png 1306x911
- a15_settings_real_648x420.png 1322x911
- a16_settings_real_resize_820x600.png 1666x1271
Deleted stale artifacts: a5_1120_failed.png, a14_settings_real_760x560.png (DPI-virtualized), a17_1120_highcontrast.png, a18_1120_dark_reserved.png, old settings page1-5/scrolled/validation crops.

docs/ui-redesign/evidence/settings_pmv2_measurements.txt is the raw native-probe + 96-DPI-harness output.

---

## 10. Remaining limitations / what the next review should judge

1. **No 96-DPI display**: A14 cannot be a true 100% full-window screenshot. It is covered by the explicit PMv2 96-DPI harness measurement plus a true 200% full-window capture. This is the alternative allowed by DR-1.
2. **System high contrast was not enabled**: A17 is code/flag-verified only; the host palette was not switched. The old dark image is gone and is not evidence.
3. **Main window captures are offscreen D2D frames** (with the real native EDIT composited). A7-A9 are harness renders at 120/144/192 DPI, not live screen captures on separate monitors.
4. **A12 field focus**: t12 adds the standard 2-DIP focusOuter/1-DIP focusInner ring when Destination is focused, in addition to the danger/accent field border. The two captures, invalid-state gating output and 18-stop valid tab assertion are the evidence.
5. **Native controls** keep OS chrome (buttons/comboboxes/checkboxes/scrollbar); page/footer chrome is now token-painted. This residual is unchanged and documented.
6. **A18 host state**: this host originally had client-area animation disabled; the harness toggled it on/off and restored the original value.

---

## 11. Boundary check

- t10 product source: src/ui/SettingsDialog.cpp (page/footer chrome, DR-5).
- t12 product source: src/ui/MainWindow.cpp (invalid-destination canStart/focus/StartOperation gating, DR-7) and src/ui/Renderer.cpp (focused field focus ring, DR-8).
- src/core/, tests/, CMakeLists.txt, Theme.h, src/ui/Renderer.h, SettingsDialog.h, TrayIcon.* are unchanged across t10/t12.
- Docs/tools/screenshots changed for evidence and reproducibility.
