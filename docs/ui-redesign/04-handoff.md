# 04 — SuperCopy UI redesign handoff

Status: final handoff after t13 PASS. The binding review is docs/ui-redesign/03-verification.md
(t13); the earlier t6 PASS is superseded and must not be cited as the final verdict. This document
describes the shipped UI system, its exact tokens and components, how to verify it, the design
rulings, and the deliberately deferred Phase-2 work. No source, test or CMake file was modified by
this documentation task.

## 1. Shipped change summary, mapped to files

| File | Shipped change |
|---|---|
| src/ui/Theme.h | New token layer: 32 semantic color tokens with light/dark/high-contrast palettes; 7 type roles 20/16/14/12/11 DIP at 400/600; spacing 4/8/12/16/24/32; radii 4/6/8; strokes 1/2/3; hard elevation 2/4 DIP; motion 90/150/200 ms plus cubic-bezier helpers; component metrics; DIP/rect helpers. Light is shipped; dark values are reserved; high contrast maps to GetSysColor. |
| src/ui/Renderer.h | Extended UiHit/Layout/UiModel/RowView for the shipped command row, form, list header/body, options rail, status strip, empty state, focus/hover/pressed and glyph data. Legacy fields retained for compatibility. |
| src/ui/Renderer.cpp | Rebuilt drawing against Theme.h: DrawCommandRow, DrawForm, DrawList, DrawOptionsRail, DrawStatusStrip; DrawButton/Checkbox/Segmented/Stepper/ProgressBar; DrawFolderGlyph/DrawFileGlyph/DrawCheckGlyph; focus rings; 24 cached DirectWrite formats; tabular figures and ellipsis trimming; three brush palettes. |
| src/ui/MainWindow.h | Layout/UiModel state, single effective DPI, tooltip state, focus model, motion timer, destination validation, frame clock. |
| src/ui/MainWindow.cpp | Native File/Tools/Help menu (IDs 40001-40005/40101-40103/40201-40202); exact regular/compact/tight layout; one effective DPI; WM_GETMINMAXINFO/WM_DPICHANGED; keyboard/focus model; native tooltips; coherent status model; Settings/tray wiring; About; destination-validity gating and focused-invalid ring integration (t12). |
| src/ui/SettingsDialog.h | Native resizable Settings with parentDpi-aware Show signature. |
| src/ui/SettingsDialog.cpp | 760x560 DIP default, 640x420 DIP minimum, work-area clamp; left nav (General/Transfer/Behavior/Integration/Updates/Advanced); scrollable native page host; pinned 32-DIP footer (Restore defaults/Save/Cancel); token-painted page/footer chrome (surface, 1-DIP border, radius 8); native controls retained; no Apply. |
| src/ui/TrayIcon.cpp | Contract comment only; labels/order/IDs and native menu behaviour unchanged (Open SuperCopy default, Pause/Resume, Cancel, Settings..., Check for Updates..., Exit). |
| docs/ui-redesign/02-design-system.md | Implementation contract; §3.8 wording updated for the approved 12-DIP code-drawn file/folder glyph exception. |
| docs/ui-redesign/03-verification.md | Binding t13 verification report: build/tests/selftest, A1-A20 evidence, PMv2/96-DPI Settings measurements, state-model matrix, capture method, limitations. |
| docs/ui-redesign/screenshots/ | Final captures: main states/DPI/compact/tight/focus/states, Settings full PMv2 windows. |
| docs/ui-redesign/tools/ | Reproducible harnesses/probes and the resource extractor. |
| docs/ui-redesign/01-* and evidence/ | FastCopy archaeology and provenance used to derive the IA; not product code. |

No src/core, tests/, CMakeLists.txt or build logic changed for the UI redesign. The t12 product
fixes in MainWindow.cpp/Renderer.cpp are shipped; the t10 Settings chrome and t9 tooltip/compact
label repairs are shipped.

## 2. Tokens and components

### 2.1 Color

Implementation: Theme.h:45-112 (values), 114-237 (ColorToken/palettes), 246-293 (high contrast),
295-297 (D2D1 conversion). Values are sRGB; alpha only for shadow/scrim.

| Token | Light | Dark (reserved) |
|---|---|---|
| Canvas | #F3F3F3 | #1F1F1F |
| Surface | #FFFFFF | #2B2B2B |
| SurfaceRaised | #FFFFFF | #323232 |
| SurfaceSunken | #EDEDED | #181818 |
| SurfaceHover | #F7F7F7 | #383838 |
| BorderSubtle | #E1E1E1 | #3D3D3D |
| BorderControl | #808080 | #8C8C8C |
| TextPrimary | #1B1B1B | #FFFFFF |
| TextSecondary | #5C5C5C | #C7C7C7 |
| TextTertiary | #666666 | #A0A0A0 |
| TextDisabled | #A6A6A6 | #6E6E6E |
| TextOnAccent | #FFFFFF | #000000 |
| Accent | #0F6CBD | #4CC2FF |
| AccentHover | #115EA3 | #6FD0FF |
| AccentPressed | #0C3B5E | #2A9FD8 |
| AccentSubtle | #E5F1FB | #1B3A4B |
| Success | #107C10 | #6CCB5F |
| Warning | #9D5D00 | #FCE100 |
| Danger | #C42B1C | #FF99A4 |
| DangerHover | #A4262C | #FFB3BC |
| DangerPressed | #8E1F1F | #E06C78 |
| Selection | #CCE4F7 | #264F78 |
| SelectionText | #1B1B1B | #FFFFFF |
| ProgressTrack | #E1E1E1 | #3D3D3D |
| ProgressFill | #0F6CBD | #4CC2FF |
| ProgressPaused | #9D5D00 | #FCE100 |
| FocusOuter | #000000 | #FFFFFF |
| FocusInner | #FFFFFF | #000000 |
| Shadow | #000000 10% | #000000 35% |
| ShadowStrong | #000000 12% | #000000 45% |
| Scrim | #000000 40% | #000000 60% |
| Transparent | #00000000 | #00000000 |

Contrast: TextPrimary 17.22:1 on Surface; TextSecondary 6.69:1; TextTertiary 5.74:1; BorderControl
3.95:1 on Surface and 3.37:1 on SurfaceSunken; Accent 5.38:1 on Surface; TextOnAccent 5.38:1 on
Accent; SelectionText 13.13:1 on Selection; FocusOuter 18.93:1 on Canvas. TextDisabled is exempt.
High contrast maps Canvas/Surface/Surface* to COLOR_WINDOW, text to COLOR_WINDOWTEXT, borders to
COLOR_WINDOWFRAME, accent/selection to COLOR_HIGHLIGHT, selection text to COLOR_HIGHLIGHTTEXT,
disabled to COLOR_GRAYTEXT, progress track to COLOR_3DSHADOW; it is not dark mode.

### 2.2 Typography

Implementation: Theme.h:303-318; Renderer text formats at Renderer.cpp:241-350, DrawString 1346-1391.
Family: Segoe UI Variable Text, fallback Segoe UI (found through IDWriteFontCollection). Weights only
400/600. Numeric text uses tabular figures when the font supports them; no font substitution.

| Role | Size DIP | Line DIP | Weight | Use |
|---|---:|---:|---:|---|
| display | 20 | 24 | 600 | Empty-state title |
| title | 16 | 20 | 600 | Settings/section title |
| body | 14 | 18 | 400 | Base labels, rows, fields |
| bodyStrong | 14 | 18 | 600 | Buttons, selected segment, state line |
| caption | 12 | 16 | 400 | Metadata/helper/status detail |
| captionStrong | 12 | 16 | 600 | Column headers, group labels, percent |
| micro | 11 | 14 | 400 | Footnotes only |

### 2.3 Spacing, radius, stroke, elevation, motion

Implementation: Theme.h:326-331 (spacing), 337-339 (radius), 345-352 (stroke), 358-359
(elevation offsets), 365-425 (motion/easing); Renderer Fill/Stroke helpers 1266-1294.

| Scale | Values DIP |
|---|---|
| spacing | 4, 8, 12, 16, 24, 32 |
| radius | 4 (checkbox/segment thumb/progress), 6 (buttons/fields/segments/stepper), 8 (cards/list/page) |
| stroke | control 1, divider 1, focus outer 2, focus inner 1, selected bar 3, glyph 2 |
| elevation | 1: offset 0/2 DIP + 10% shadow; 2: offset 0/4 DIP + 12% shadow (reserved) |
| motion | fast 90 ms, normal 150 ms, slow 200 ms; standard cubic-bezier(0.2,0,0,1), enter (0.4,0,1,1); reduced motion = 0 ms |

Motion honors SPI_GETCLIENTAREAANIMATION. v1 animates only the progress fill (16 ms timer, 150 ms
normal); button, selection and focus state colors snap. The 90/150/200 ms tokens are the Phase-2
motion-polish source of truth. No looping animation.

### 2.4 Component metrics

Implementation: Theme.h:431-500; Layout in MainWindow.cpp:3024-3254.

| Component | Metrics |
|---|---|
| Command row | 44 DIP; Add Files/Add Folder 128x32; Remove 96x32; Clear 80x32; selection summary right, 12/400 tabular |
| Primary action | 36 DIP high; Copy 132, Move 112, Pause/Resume 112, Cancel 96; 8-DIP gap |
| List | header 36; row 32; frame radius 8; Name/Size/State/Progress; wide columns 88/96/120 + 12 gaps; compact 72/80/96 + 8 gaps |
| Progress | track 8 high; cell track = cellW-36, 6 high; percent 28 DIP, 12/600 tabular |
| Checkbox | 20x20 box, 4 radius, 8 gap, 32 row hit target |
| Segmented | 32 high; mode 200 (2x100); policy inner rail width (3 equal); thumb radius 4 |
| Stepper | 128x32 (32 minus + 64 value + 32 plus); range 0-32, 0 = Auto |
| Glyphs | 12 DIP; 2-DIP stroke; file page / folder path; no image/font asset |
| Scrollbar | 4 DIP thumb/track, 6 DIP inset (rail/list) |
| Empty | max 360 wide; title 28; body 44; buttons 128x32; body hidden <160, title-only <96 |
| Status | 104 DIP regular / 88 compact; progress 8; state 14/600; detail 12/400; action cluster 300 regular / 232 compact |

### 2.5 Component contracts and implementation

| Component | Implementation | Notes |
|---|---|---|
| Native menu bar | MainWindow.cpp:2704-2771 | File/Tools/Help native HMENU; enable states; About icon-less MessageBox with Updater::GetCurrentVersion(); no owner-draw. |
| Command row | Renderer.cpp:571-617 | secondary/tertiary buttons + selection summary; 44 DIP; hover/pressed/focus/disabled. |
| Buttons | Renderer.cpp:1421-1453 | Primary/Secondary/Tertiary/Danger; exact fills/borders/text; 32/36 DIP; focus ring; Cancel is secondary+danger text. |
| Source/destination fields | Renderer.cpp:619-700; MainWindow.cpp:3400-3444 | D2D frame + native EDIT; 2-DIP accent/danger border; t12 2-DIP outer/1-DIP inner focused ring; invalid disables actions. |
| Checkbox | Renderer.cpp:1454-1495, 1615-1628 | 20x20, 4 radius, check path vector; 32-DIP row target. |
| Segmented | Renderer.cpp:1496-1544 | mode/policy; selected thumb; keyboard arrows/Home/End. |
| Stepper | Renderer.cpp:1545-1597 | 128x32; 2-DIP plus/minus glyphs; 0=Auto; range 0-32. |
| File list/header/glyphs | Renderer.cpp:702-943, 1630-1655 | header columns; 32-DIP rows; 12-DIP vector glyphs; hover/selection/focus/3-DIP state bar; tooltip target. |
| Empty state | Renderer.cpp:702-800 | title/body/actions; 160/96 thresholds; no illustration. |
| Options rail | Renderer.cpp:945-1062 | 3 cards (Transfer/Copy options/Performance); 2x2 checkboxes; rail scroll/clip at compact. |
| Status strip | Renderer.cpp:1146-1264 | progress/percent/state/detail; state-based action cluster; no log pane. |
| Settings dialog | SettingsDialog.cpp:52-129, 319-344, 389-470, 885-940, 1296-1313, 1455 | Native resizable 760x560 / 640x420 min; nav 200/180; page 512/420; footer 32; token-painted cards; native controls. |
| Tray menu | TrayIcon.cpp | Native popup, labels/order/IDs unchanged; Open default; Pause/Resume/Cancel/Settings/Updates/Exit. |

## 3. Interaction, state and keyboard model

### 3.1 Action state

| State | Visible actions | Rules |
|---|---|---|
| Idle/Ready | Copy (primary), Move (secondary) | enabled only with entries, non-empty destination, destinationValid, empty destinationError |
| Running | Pause (primary), Cancel (secondary + danger text) | Copy/Move hidden; Pause enabled |
| Paused | Resume (primary), Cancel | Copy/Move hidden |
| Completed/Failed/Cancelled | Copy, Move | per input validity |
| Empty/invalid | Copy, Move disabled | not hit-tested/focusable; StartOperation guarded |

Invalid destination: 2-DIP danger field border, focus ring when focused, detail message, Copy/Move
disabled. The t12 gate is duplicated in HitTest/activation (MainWindow.cpp:3377-3378), UiModel
(4196-4197), StartOperation (3742) and BuildFocusOrder (2259-2262).

### 3.2 Focus and keyboard

Valid focus order (18 stops): Add Files, Add Folder, Remove, Clear, Source, Destination, Browse,
Mode, Policy, Verify, Timestamps, Attributes, ACL, Workers−, Workers+, List, Copy, Move. Invalid
destination removes Copy/Move (16 stops). Idle list-empty adds Empty Add Files/Empty Add Folder and
omits List/Copy/Move. Destination is immediately before Browse.

Keys: Tab/Shift+Tab; Space/Enter activation; Space toggles checkbox; arrows move segmented/stepper/
list; Home/End; PageUp/PageDown; Delete removes selected; Ctrl+O Add Files; Ctrl+Shift+O Add Folder;
Ctrl+, Settings; Esc closes menu/dialog and never cancels; EDIT handles text/IME and Tab exits. Focus
ring is 2-DIP focusOuter + 1-DIP focusInner; field border remains accent/danger. Native menu/tray and
native Settings controls keep OS focus behavior.

Tooltips (t9): native TOOLTIPS_CLASS tracks the Name cell, command-row summary and status detail only
when DirectWrite measurement proves truncation; shows full path/summary/detail; hides on leave,
wheel, key, press, resize, DPI, menu, modal, focus loss. Compact Remove/Clear use 8-DIP horizontal
inset so labels fit without changing §4.5 rects.

## 4. DPI and compatibility

- One effective DPI feeds ComputeLayout, Renderer::OnDpiChanged and the native EDIT
  (MainWindow.cpp:1345-1392, 2668-2702, 3476-3481). Priority: GetDpiForWindow, GetDpiForMonitor,
  GetDeviceCaps; default 96.
- Px = lround(DIP * dpi / 96) only for HWND/native rects; D2D draws in DIPs with the same DPI.
- Default 1120x760 DIP; minimum 880x620 DIP; work-area-aware minimum below that; compact 720x450,
  tight 640x360. WM_GETMINMAXINFO uses AdjustWindowRectEx; WM_DPICHANGED re-applies the one DPI.
- 100%: 1120x760 / 880x620; 125%: 1400x950 / 1100x775; 150%: 1680x1140 / 1320x930; 200%:
  2240x1520 / 1760x1240. A 1440x900 work area is 1152x720 DIP at 125%, 960x600 at 150%, 720x450 at
  200%; compact/tight reflow keeps destination, actions, progress and Pause/Resume/Cancel on-surface.
- Settings: 760x560 default, 640x420 min, real 820x600 resize; at 200%/1440x900 clamp 648x420;
  96-DPI geometry measured as client 760x560, outer 776x599, nav/page/footer exact, min client
  640x420/outer 656x459.
- Win7 SP1 → Win11, static CRT, one exe, Direct2D 1.0/DirectWrite; no D2D 1.1 effects, no new
  DLL/font/image/asset. Native destination EDIT and native Settings controls are deliberate for
  IME/accessibility/OS theming.

## 5. Verification evidence and capture method

Binding report: docs/ui-redesign/03-verification.md (t13 PASS). It records build/test/selftest,
A1-A20 status, the state-model matrix, PMv2/96-DPI settings measurements, capture methods and
limitations. The superseded t6 PASS is not claimed.

Screenshots: docs/ui-redesign/screenshots/
- Main: a1_1120_empty, a2_1120_rows, a2b_1120_no_destination, a3_1120_running, a4_1120_paused,
  a5_1120_completed_errors, a6_880_rows, a7_1120_rows_125pct, a8_1120_rows_150pct,
  a9_1120_rows_200pct, a10_720_compact_rows, a10_720_compact_empty,
  a10_720x420_workarea_clamped, a11_640_tight_rows, a12_focus_dest_invalid,
  a12_focus_dest_valid, a13_button_states, a17_1120_highcontrast_flag.
- Settings: a14_settings_200pct_760x560, a15_settings_real_648x420,
  a16_settings_real_resize_820x600, settings_min_640x420_page5,
  settings_200pct_760x560_page0, settings_page0_general_200pct.
- Measurements: docs/ui-redesign/evidence/settings_pmv2_measurements.txt.
- FastCopy IA: docs/ui-redesign/evidence/ (Help/Option menus, Main Settings, Explorer provenance
  corrections).

Capture method: main-window frames are offscreen Direct2D DIB renders from
tools/harness_layout.cpp, which links the real MainWindow.cpp/Renderer.cpp and composites the real
native EDIT pixels (WM_PRINTCLIENT) at its inset. This is why OS chrome (title bar/menu bar) is not in
the main screenshots; do not treat that as a UI defect. Settings captures are full live PMv2 windows
from tools/probe_settings.ps1 + probe_settings_native.cpp; the 96-DPI geometry is measured by
tools/harness_settings.cpp. A17 is code/flag only; A18 is harness/code only.

Commands:
    powershell -NoProfile -ExecutionPolicy Bypass -File .\build.ps1
    ctest --test-dir build -C Release --output-on-failure
    build\Release\SuperCopy.exe --selftest
    build\Release\SuperCopy.exe --selftest --fail-render   (expected 1)
    build\Release\SuperCopy.exe --selftest --copy-src ... --copy-dst ... (expected 0)
    build\Release\SuperCopy.exe --selftest --sources ... --move --copy-dst ... (expected 0)

## 6. Design-review rulings

- t13 PASS is the binding final review. It closed DR-7 (destination-validity gating in both canStart
  paths, StartOperation guard, focus-order omission) and DR-8 (2-DIP focusOuter + 1-DIP focusInner in
  addition to the danger/accent field border). A12 invalid/valid captures and the 16/18-stop harness
  assertions are the evidence.
- DR-1..DR-6 remain closed: full PMv2 A14/A15/A16 windows + 96-DPI measurement; true 720x420 and
  640x360 margins; coherent A1/A2/A2b/A5; A18 harness/code; token-painted Settings chrome.
- 12-DIP code-drawn vector file/folder glyphs are approved as an exception to the former §3.8 "no
  icon" wording. They use no image or glyph-font asset, 2-DIP stroke and token colors, and do not
  change row/column geometry. The wording in 02 §3.8 is updated.
- t9 repair approved: native tooltips only when DirectWrite proves truncation; compact Remove/Clear
  labels use 8-DIP inset without changing §4.5 rectangles.
- Settings is a deliberate hybrid: token-painted page/footer surface/border/radius with OS-native
  controls; the native-control residual is documented, not an unexplained inconsistency.
- No unplanned feature is claimed: no conflict/Ask UI, log pane, dark mode, per-file progress,
  separate progress window, JobMng, filters, post-process, license or Defender UI.

## 7. Known limitations and Phase-2 backlog

All items below are out of scope for this redesign; they are not claimed complete.

| Item | Status / reason |
|---|---|
| Full screen-reader UIA/MSAA tree | Phase 2. V1 has keyboard/focus and native menu/EDIT behavior; custom controls are not fully announced. |
| Conflict/Ask UI | Phase 2. src/core supports Ask but MainWindow sets the conflict callback to nullptr; core untouched. |
| Activity log pane | Phase 2. Status detail is the only run feedback; no log pane. |
| Separate progress window | Phase 2. The in-window status strip is the only progress surface. |
| Dark mode | Phase 2. Dark tokens are reserved; v1 always selects Light; no system dark query or DWM dark title bar. |
| Per-file granular byte progress | Phase 2. The list Progress column is the existing coarse entry aggregate; no per-byte row progress. |
| Hover/pressed/focus color transitions | Phase 2 motion polish. V1 snaps interactive color states; only the progress fill tweens (150 ms) and reduced motion snaps it. |
| About version source | Accepted limitation. About uses Updater::GetCurrentVersion() because no RT_VERSION resource is embedded; adding a version resource is out of scope. |
| Menu-bar OS chrome/tooltip visual capture | Verification limitation. Main frames are offscreen and omit OS chrome; tooltips are implemented and harness-verified but not visually captured. |
| A17 high contrast / A18 reduced motion | A17 is code/flag-verified only (system HC palette not enabled); A18 is harness/code-verified (timer kill/progress snap) and not a screenshot. |
| No 96-DPI display | A14 100% is harness-measured (client/outer/nav/page/footer) plus a full 200% capture; no false 100% screenshot claim. |

## 8. Rules for extending the system

1. **Tokens only.** Add/modify a value in Theme.h and in 02's token table. No literal color, spacing,
   radius, stroke, type size, elevation or motion value in a drawing function.
2. **Reuse components.** Use the existing Draw* primitives and Layout/UiModel fields; add new fields
   with defaults so old callers compile. Do not create a one-off button/field/list style.
3. **States.** Every interactive control defines rest/hover/pressed/disabled/focused/selected as
   applicable, a 2-DIP outer + 1-DIP inner focus ring, and a >=32-DIP hit target.
4. **DIPs and DPI.** Author in DIPs; use Px() only for native HWND rects; use one effective DPI for
   layout/renderer/EDIT; verify at 100/125/150/200% and at 720x450/640x360 compact/tight.
5. **Type and content.** Use the 7 roles and 400/600 only; tabular numerals for numbers; use
   DirectWrite measurement + ellipsis + native tooltip for truncation; no new fonts or images.
6. **Settings.** Keep native controls for IME/accessibility; token-paint the page/footer chrome only;
   keep the 760x560/640x420 metrics, footer, and no Apply unless the contract changes.
7. **Evidence.** Extend tools/harness_layout.cpp (or probe_settings_native.cpp for Settings), add a
   screenshot under docs/ui-redesign/screenshots/, update 03-verification.md, and run build.ps1,
   ctest and the selftest variants before claiming completion.
8. **Scope.** Any new feature must first be added to 02's scope/mapping and justified against the
   FastCopy evidence; do not add UI for deferred items without a new design contract. Do not touch
   src/core for UI convenience.

End of handoff.
