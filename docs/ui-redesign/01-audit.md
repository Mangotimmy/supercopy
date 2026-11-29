# 01 — Current UI audit (SuperCopy) and must-not-regress list

Scope: the shipped UI in src/ui plus the code paths that feed it. Read-only audit: no source,
test, CMake or build output was modified. Evidence is a full read of src/ui/Renderer.h/.cpp,
src/ui/MainWindow.h/.cpp, src/ui/SettingsDialog.h/.cpp and src/ui/TrayIcon.h/.cpp, plus read-only
runs of dist\SuperCopy.exe. The FastCopy IA that the redesign must follow is documented separately
in 01-fastcopy-binary-evidence.md.

Build audited: dist\SuperCopy.exe, 521,216 bytes, 2026-10-21 00:33:12,
SHA-256 3C544A3F0B963A96341BBA376BDB3D7BADE37AE8E2C2B4EF20D20C5115A9C26D.
Host: 1440x900 work area, effective window DPI 192 (200%), per-monitor-v2 manifest.

Evidence images (SHA-256 in section 7):
- evidence/supercopy_main_1000x700.png — fresh main window, PrintWindow
- evidence/supercopy_main_1400x915.png — main window resized to 1400x915
- evidence/supercopy_settings_728x450.png — modal settings dialog
- evidence/supercopy_current_ui2.png — earlier capture supplied with the task

![Current main window at 1000x700](evidence/supercopy_main_1000x700.png)

![Current settings dialog at 728x450](evidence/supercopy_settings_728x450.png)

Verdict: not ready for visual polish. The current window is functional but has one P1 layout blocker
(200% DPI), no menu/information architecture, no keyboard or UI Automation path for any custom
control, no conflict UI, a clipped fixed-size settings dialog, and no design-token layer. Fix the
structural defects first; otherwise a Fluent restyle would only re-skin a broken frame.

## 1. What the current UI actually is

| Surface | Implementation | Current shape |
|---|---|---|
| Main window | Custom class, one D2D HWND render target, one native EDIT child | 1000x700-DIP design, 42-DIP toolbar, virtualized 30-DIP list, bottom destination row, 44-DIP action row, 78-DIP status strip, optional 100-DIP advanced panel. |
| Toolbar | D2D-drawn buttons | Add Files, Add Folder, Remove, Clear; right-aligned selection count. |
| Source list | D2D virtualized rows | Name + state; directory marker is a 14-DIP blue rounded square; no columns. |
| Destination | Native EDIT placed inside a D2D-drawn rounded box | Single-line path, Browse button, no cue banner, no drop target. |
| Actions | D2D-drawn | Copy and Move, 130x36 and 130x36 DIP, both primary-blue. |
| Status | D2D-drawn | Progress track, one concatenated status line, Pause/Resume/Cancel. |
| Advanced | D2D-drawn disclosure | ">  Advanced" text, Verify/timestamps/attributes/ACL checkboxes, policy cycle button, workers minus/plus. |
| Settings | Separate custom top-level window with native child controls | Fixed 720x430-DIP two-column form, Restore defaults/Save/Cancel; no left navigation. |
| Tray | Shell_NotifyIcon + popup menu | Open, Pause/Resume, Cancel, Settings..., Check for Updates..., Exit. |

The UI is a Direct2D island with a native EDIT and a native-control settings window. That split is
the root visual inconsistency (finding UI-A6).

## 2. Defects, severity-sorted

| ID | Sev | Defect | File:line (primary) | Evidence |
|---|---|---|---|---|
| UI-A1 | P1 | At the audited 200% DPI the main window is created below its own advertised minimum; the capture shows only toolbar and list — destination, Copy/Move, Pause/Resume/Cancel and the status strip are off-surface. | MainWindow.cpp:404-417, 826-831, 1843-1897 | evidence/supercopy_main_1000x700.png; measured window 1000x700 px, client 987x664, DPI 192 (500x350 DIP vs a 620x430-DIP minimum). |
| UI-A2 | P1 | No menu bar and no in-window Settings/Help/About/Log commands. Settings is reachable only through the tray menu or the hidden --settings-dialog test message. | MainWindow.cpp:404-406 (no menu), 882-884 (test-only OpenSettings), 1220-1222 (tray only); src/resource.rc:1-6 (no menu resource) | FastCopy menu 9500 has File/JobMng/Option/Help; SuperCopy has none. |
| UI-A3 | P1 | Custom-drawn controls have no keyboard focus path, no focus ring and no UI Automation/MSAA. Tab/Space/Enter cannot activate Add Files, Add Folder, Remove, Clear, Browse, Copy, Move, Advanced, Pause, Resume or Cancel. | MainWindow.cpp:1614-1646 (only Delete/arrows/PageUp/PageDown); no WM_GETOBJECT or UiaReturnRawElementProvider in src/ui; Renderer.cpp:341-355 draws without focus state | Code inspection; keyboard-only run. |
| UI-A4 | P1 | No conflict/Ask dialog. The engine conflict callback is always null, and the policy UI can only represent Overwrite/Skip/Rename; a persisted Ask is shown as Overwrite. | MainWindow.cpp:449, 929, 988 (SetConflictCallback(nullptr)); 2278-2283 (CurrentPolicy); SettingsDialog.cpp:138-150 (Ask shown as Overwrite) | DESIGN.md §9 requires Ask; no ConflictDialog.* exists in src/ui. |
| UI-A5 | P1 | Settings window is fixed at 720x430 DIP, not resizable and not scrollable; at the audited 200% DPI it is 728x450 px (364x225 DIP), so the right column and Save/Cancel are clipped. | SettingsDialog.cpp:18-24, 595-611, 614-617 | evidence/supercopy_settings_728x450.png; only the General/left column is visible. |
| UI-A6 | P1 | Two visual languages and no design-token layer: D2D main window (#F3F4F6, #1F2328, #2563EB, 13/11-DIP Segoe UI) vs native settings (COLOR_BTNFACE, 9-pt Segoe UI, 3D control metrics). No dark mode, no system accent, no high-contrast branch. | Renderer.cpp:49-61, 256-269, 302; SettingsDialog.cpp:109-113, 515-520, 583-584 | Side-by-side captures; grep finds no SystemParametersInfo(SPI_GETHIGHCONTRAST), DwmSetWindowAttribute, SetWindowTheme or dark-mode query in src/ui. |
| UI-A7 | P2 | Workflow order is inverted relative to FastCopy IA: destination and primary actions are below a large list, so the user fills sources first and discovers the destination afterwards. FastCopy puts Source/DestDir at the top and the action cluster in the right rail. | MainWindow.cpp:1883-1897 (actions/destination below list); Renderer.cpp:490-508 | Main window capture; FastCopy 2331 layout in 01-fastcopy-binary-evidence.md §4.3. |
| UI-A8 | P2 | Empty state is one long no-wrap centered sentence, clipped at the right edge in the capture; it has no second line, no action affordance and no explanation of the destination. | Renderer.cpp:365-367 | evidence/supercopy_main_1000x700.png ("No files or folders yet - use Add Fil..."). |
| UI-A9 | P2 | List rows show only name + state. Size, date, destination and full path are not shown; long names are clipped by the text rect with no ellipsis or tooltip. | Renderer.h:55-61; Renderer.cpp:390-404; MainWindow.cpp:2644-2674 | Row model has no size/date fields; SourceEntry.size is never rendered. |
| UI-A10 | P2 | The list scrollbar is decorative: it is drawn but not hit-tested or draggable; only the wheel and keyboard page keys scroll. | Renderer.cpp:421-442 ("visual only; the wheel handles scrolling"); MainWindow.cpp:1961-2013 (HitTest has no scrollbar) | Code inspection. |
| UI-A11 | P2 | No hover, pressed or focus visual state for any D2D button, checkbox or the advanced toggle. DrawButton only branches on enabled/primary. | Renderer.cpp:575-603; no WM_MOUSEMOVE/TrackMouseEvent in MainWindow.cpp | Code inspection; interaction run. |
| UI-A12 | P2 | Per-file progress is coarse: the row progress bar is derived from finished child counts, so a single large file stays at 0% until it completes. | MainWindow.cpp:2663-2673; Review §9.1 UI-13 (OPEN) | Code inspection. |
| UI-A13 | P2 | Destination is a bare native EDIT: no WS_TABSTOP, no cue banner, no drop target, no inline validation; errors appear only in a modal MessageBox after Start. | MainWindow.cpp:907-911, 2016-2028, 2296-2307 | FastCopy supports dropping a folder into DestDir (FastCopy_eng.htm:209); SuperCopy only accepts drops on the top-level window (WM_DROPFILES at MainWindow.cpp:849-851). |
| UI-A14 | P2 | No log pane and no end-of-run error summary. Only one result string is kept and painted in the status line. | MainWindow.h:209; MainWindow.cpp:2558-2565; Renderer.cpp:530-540 | DESIGN.md §16 requires an on-screen error summary; FastCopy has three RichEdit panes + Error Log. |
| UI-A15 | P2 | Settings has no Apply, no left navigation and no per-page grouping; 20 controls are flattened into two columns with hardcoded coordinates and two different label columns (20/250/390). | SettingsDialog.cpp:18-24, 198-297, 287-294 | FastCopy 2333 + pages 601-614 show the target pattern; SuperCopy has Restore defaults/Save/Cancel only. |
| UI-A16 | P2 | Toolbar labels have no icons and no mnemonics; Remove/Clear are visually identical to Add; disabled buttons do not explain why they are disabled. | Renderer.cpp:347-350, 575-588 | Capture; labels "Add Files", "Add Folder", "Remove", "Clear". |
| UI-A17 | P2 | Fixed light palette ignores Windows dark mode and the user accent color; the title bar is never opted into dark mode. | Renderer.cpp:256-269, 302; no DwmSetWindowAttribute/theme query | Code inspection; host is Windows 11. |
| UI-A18 | P2 | Control-boundary contrast is too low: #D8DCE3 border on #FFFFFF = 1.38:1 (WCAG 1.4.11 non-text needs 3:1); disabled #A0A6AE on white = 2.45:1; secondary text #6B7280 on the #F3F4F6 background = 4.39:1, just below 4.5:1. | Renderer.cpp:259, 268 | Calculated from the literal colors. |
| UI-A19 | P3 | Startup creates a 1024x760 px window, shows it, then resizes to the DIP design; this produces a visible resize/flash and complicates first-frame geometry. | MainWindow.cpp:404-420; OnInitialLayout at 1655-1665 | Code inspection; run. |
| UI-A20 | P3 | Tray menu omits About/Help/Open log; Settings is only there. | TrayIcon.cpp:96-110; MainWindow.cpp:1198-1225 | Code inspection. |

## 3. Detailed findings

### UI-A1 (P1) — 200% DPI window below its own minimum

The window is created at a fixed 1024x760 px (MainWindow.cpp:404-406), shown, then sized by
FitWindowToDipSize(hwnd, m_dpi, 1000, 700, true) (MainWindow.cpp:415-417). FitWindowToDipSize
multiplies by dpi/96 and then clamps to the work area (MainWindow.cpp:142-155). WM_GETMINMAXINFO
advertises a 620x430-DIP minimum (MainWindow.cpp:826-831), i.e. 1240x860 px + frame at 192 DPI.
The audited run produced a 1000x700-px window (client 987x664) at 192 DPI: 500x350 DIP, below the
advertised minimum. The capture shows the toolbar and the list only; the destination row, actions
and status strip are not on the visible surface.

This is not a cosmetic issue: the primary action (Copy/Move) and the progress/ETA/pause controls
are unreachable at the audited configuration. The redesign must compute one effective DPI, size
the initial window from it after WM_DPICHANGED/first layout, enforce the minimum, and make the
layout reflow (or scroll) when the work area is smaller than the design.

Note: the earlier review claimed PH2-4 fixed the settings clipping; the current capture shows it
still clips at 200% because the dialog is fixed at 720x430 DIP and not scrollable
(SettingsDialog.cpp:595-596, 614-617). Do not treat the previous status as evidence for the
current build.

### UI-A2 (P1) — no menu bar, hidden Settings

MainWindow.cpp:404 creates a plain WS_OVERLAPPEDWINDOW with no menu and no SetMenu call.
src/resource.rc only embeds the icon and manifest (lines 1-6); menu 9500 does not exist in
SuperCopy. The only user-facing Settings entry is the tray menu (TrayIcon.cpp:107 →
MainWindow.cpp:1220-1222). The hidden --settings-dialog flag posts kMessageOpenSettings
(MainWindow.cpp:882-884, main.cpp:39-40) but that is a verification hook, not product UI.

FastCopy's IA is carried by its four top-level menus (01-fastcopy-binary-evidence.md §3). A
professional copy tool needs at least File (Add files/folder, Open log, Exit), Tools/Option
(Settings, Shell integration), Help (Help, Check update, About). This is an IA defect, not just a
missing visual.

### UI-A3 (P1) — custom-drawn controls are keyboard- and screen-reader-invisible

All primary controls are painted by Renderer (DrawToolbar, DrawAdvanced, DrawDestination,
DrawActions, DrawStatus; Renderer.cpp:341-545) and hit-tested in MainWindow::OnLeftButtonDown
(MainWindow.cpp:1517-1612). There are no child HWNDs for them. WM_KEYDOWN only handles Delete and
list navigation (MainWindow.cpp:1614-1646); there is no Tab, Space, Enter, Escape, mnemonic or
focus-ring handling. There is no WM_GETOBJECT, IAccessible, or UIA provider anywhere in src/ui.

Consequences: a keyboard-only user cannot add files, choose a destination, start a copy, pause or
cancel. A screen reader sees one custom window with an EDIT child. This is a P1 accessibility
blocker for the redesign; it must be designed in, not patched after the visuals.

### UI-A4 (P1) — conflict/Ask is not implementable in the current UI

The engine supports ConflictPolicy::Ask (DESIGN.md §9), but MainWindow sets the conflict callback
to nullptr at MainWindow.cpp:449, 929 and 988, and CurrentPolicy() only maps 0/1/2 to
Overwrite/Skip/Rename (MainWindow.cpp:2278-2283). The settings combo likewise shows Ask as
Overwrite (SettingsDialog.cpp:138-150). The provided conflict screenshot is Windows Explorer's
dialog, not FastCopy's 2379 message box (see 01-fastcopy-binary-evidence.md §6), so there is no
FastCopy layout to copy; the redesign must provide its own conflict surface with target size/date,
Overwrite/Skip/Rename, and Apply-to-all.

### UI-A5 (P1) — settings dialog is not responsive

The dialog is a fixed 720x430-DIP custom window (SettingsDialog.cpp:18-24) with absolute control
coordinates (198-294) and no WM_VSCROLL, no resize frame, no reflow. It is centered and clamped to
the monitor work area (599-611), but the content is not scaled down or made scrollable. At the
audited 200% DPI the window is 728x450 px and only the left column is visible
(evidence/supercopy_settings_728x450.png); Save/Cancel are at clientWidth - 20 - 192 and are
off-window. FastCopy's 2333 shell is also fixed in DLU, but its page area is 208-219 DLU wide and
the shell is only 294 DLU; more importantly, it has a navigation column that keeps the page
content narrow. The redesign should use a resizable dialog with a scrollable page and a fixed
footer.

### UI-A6 (P1) — no design system, two rendering stacks

There is no token layer. Renderer.cpp hardcodes 14 colors (lines 256-269), six text formats at two
sizes, 13 and 11 DIP (49-61, 158-183), and corner radii 3/4 DIP. SettingsDialog.cpp uses native controls,
GetSysColorBrush(COLOR_BTNFACE), and a 9-pt Segoe UI font (109-113, 498-499, 515-520, 583-584).
TrayIcon uses the default shell menu. There is no dark-mode query, no SystemParametersInfo
(SPI_GETHIGHCONTRAST), no DwmSetWindowAttribute and no SetWindowTheme. The result is a light D2D
island plus a native form that look like two different applications, and neither follows Windows
11 theme/accent/high-contrast settings.

The design-system contract (task t2) must define semantic tokens (surface, text, border, accent,
success, warning, danger, focus, disabled), typography roles, spacing, radii, focus/hover/pressed
states and light/dark/high-contrast mappings before implementation changes any pixel.

### UI-A7 (P2) — workflow order

ComputeLayout places the list from 52 DIP down to the advanced toggle, then the destination row,
then the 44-DIP action row, then the status strip (MainWindow.cpp:1883-1897). At 1000x700 DIP the
destination is around y=524 and Copy/Move around y=572 (status strip at y=622); the list takes
the majority of the window.
FastCopy puts Source and DestDir at the top (y=3-185 DLU of a 319-DLU dialog) and the Execute/Listing
cluster at the right edge (y=149), with the log panes at the bottom. The redesign should adopt
that order: source/destination first, list/log below, actions in a stable right rail or footer.

### UI-A8 (P2) — empty state

Renderer.cpp:365-367 draws one centered line:
"No files or folders yet - use Add Files / Add Folder, or drag items here."
It is not wrapped, has no hierarchy and does not mention the destination. In the 1000x700 capture
it is clipped at the right edge. Replace with a short title, one sentence and two visible actions
(Add files / Add folder), plus a destination hint; measure with DirectWrite and ellipsize or wrap.

### UI-A9 (P2) — list information density

RowView only has name, status, progress and isDirectory (Renderer.h:55-61). Size/date/path are not
in the model. The name rect ends at right-150 DIP and the status rect takes the last 136 DIP
(Renderer.cpp:390-404); long names are clipped with no ellipsis and no tooltip. FastCopy's listing
is a detail view with a log; for SuperCopy, add Name/Size/Status columns (and optionally
Destination) and use DirectWrite trimming with a tooltip/full-path affordance.

### UI-A10 (P2) — non-functional scrollbar

Renderer.cpp:421-442 draws a 4-DIP thumb and even computes its position, but MainWindow::HitTest
has no scrollbar branch (MainWindow.cpp:1961-2013). The comment says "visual only; the wheel
handles scrolling". Either make it interactive (drag, click track, hover) or remove it; a
decorative scrollbar is worse than none.

### UI-A11 (P2) — no interaction states

DrawButton (Renderer.cpp:575-588) has only enabled/primary; DrawCheckbox (590-603) only
checked/enabled. No WM_MOUSEMOVE or TrackMouseEvent exists. There is no hover, pressed, focus or
keyboard-focus visual. A Fluent-like system needs at least rest/hover/pressed/disabled/focus for
every interactive surface; this is also the visual half of UI-A3.

### UI-A12 (P2) — per-file progress

GetRow computes row progress from entry child counters only when the entry state is Copying/Paused
(MainWindow.cpp:2663-2673): finished = done + skipped, total = all child items. A single 20-GB file
is one child, so the row bar is 0 until the file completes. The aggregate status strip is
byte-based and correct. If per-row progress is kept, the engine snapshot needs byte progress per
item (or the row should show an indeterminate state).

### UI-A13 (P2) — destination control

The native EDIT is created with WS_CHILD|WS_VISIBLE|ES_AUTOHSCROLL|ES_LEFT only
(MainWindow.cpp:907-911): no WS_TABSTOP, no cue banner, no drop target. The renderer paints a
rounded box behind it (Renderer.cpp:494-498). Dropping a folder on the destination is not
supported; WM_DROPFILES always adds to the source list (MainWindow.cpp:849-851, 1495-1515), whereas
FastCopy explicitly supports dropping a directory into DestDir (FastCopy_eng.htm:209). Inline
validation is absent; invalid destination/source relationships are reported only after Start
(MainWindow.cpp:2296-2325).

### UI-A14 (P2) — no log/error surface

The only result is m_resultText, painted as stateText in the status line (MainWindow.h:209;
MainWindow.cpp:2558-2565; Renderer.cpp:530-540). There is no per-file log, no error list and no
end-of-run summary, despite DESIGN.md §16. FastCopy's main window has two RichEdit panes and an
Error Log counter (2331 controls 3021/3023/3031/3032). The redesign should add one collapsible log
pane with severity coloring and an error count, not three panes.

### UI-A15 (P2) — settings IA

SettingsDialog creates 20 controls in a flat two-column form with absolute positions
(SettingsDialog.cpp:198-297). There is no left navigation, no Apply, no scrolling and no page
grouping. The typography is 9-pt Segoe UI (109-113) while the main window is 13/11 DIP. Restore
defaults/Save/Cancel is the only footer (287-294). FastCopy's 2333 + pages 601-614 is the target
pattern: 70-DLU navigation list, one page per concern, OK/Apply/Cancel outside the page.

### UI-A16 (P2) — toolbar affordance

Add Files and Add Folder are 92/104 DIP wide; Remove and Clear 84/70 DIP; all use the same
white rounded button with a 1-DIP border (Renderer.cpp:347-350, 575-588). There are no icons, no
mnemonics, no grouping separators and no tooltips. The only differentiation is enabled state.
A professional toolbar needs a primary/secondary hierarchy, icons or glyphs, and keyboard
mnemonics; the FastCopy reference uses real buttons with text labels and a clear source/dest
grouping, not a flat command strip.

### UI-A17/A18 (P2) — theme and contrast

The literal colors are light-only. #D8DCE3 on #FFFFFF is 1.38:1, below the 3:1 non-text
contrast requirement for control boundaries; #A0A6AE on #FFFFFF is 2.45:1 for disabled text
(disabled text is exempt, but the border is not); #6B7280 on the #F3F4F6 app background is 4.39:1,
just below 4.5:1 for the 13-DIP secondary labels. The fixed accent #2563EB also ignores the user's
Windows accent color. Add semantic tokens with measured contrast and a high-contrast mapping that
uses system colors; do not rely on a single 1-DIP border to define a control.

### UI-A19/A20 (P3) — startup and tray polish

The 1024x760 create-then-fit sequence (MainWindow.cpp:404-420) can flash and makes the first
WM_SIZE/WM_PAINT geometry inconsistent with the final DIP size. Create at the computed size or
keep the window hidden until OnInitialLayout. The tray menu (TrayIcon.cpp:96-110) has no About,
Help or Open log; add them when the menu bar lands so the two surfaces agree.

## 4. What is already good and must not regress

These are verified behaviors in the current code; the redesign must preserve them.

1. UI-free core and worker isolation. src/core never creates windows; workers cross to the UI only
   through PostMessage and the coalesced snapshot (MainWindow.h:244-269; MainWindow.cpp:2579-2642).
   Do not call HWND/D2D APIs from workers.
2. Engine lifetime ordering. m_engine is declared last so its joining destructor runs before the
   UI state it can call back into (MainWindow.h:279-281; MainWindow.cpp:441-484). The timed-out
   shutdown leak is deliberate and surfaced through ShutdownFailure.
3. D2D device-loss handling and renderer error discipline. D2DERR_RECREATE_TARGET is recoverable
   (Renderer.cpp:100-105, 319-327); text formats are device-independent and cached
   (142-196); a partially created text-format set is never cached; EndDraw always runs via the
   try/catch guard (304-317). Keep these when adding new drawing.
4. Hit-test/draw agreement. kListContentInset is shared by ListRowRect and ListRowFromY
   (Renderer.h:103-120); row geometry must stay single-source when the list is redesigned.
5. Tray lifecycle and no-sound policy. TaskbarCreated re-registration, ReAdd, close-to-tray and
   NIIF_NOSOUND balloons are implemented and covered by selftest/tests (REVIEW.md §11.1 PH2-1/
   PH2-2). Do not add a sound or an icon to a MessageBox.
6. Settings persistence robustness. UTF-8 BOM stripping, NUL rejection, depth cap, duplicate-key
   policy, unique temp + atomic rename, corrupt-file .bad backup and relative-path normalization
   are implemented and tested (REVIEW.md §11.1 PH2-9/PH2-10/PH2-11). The redesign may change the
   settings UI, not the storage guarantees.
7. Close-while-running guard. The TaskDialog/MessageBox fallback offers Minimize/Cancel/Abort with
   Abort as the default (REVIEW.md §11.1 PH2-8); keep the non-destructive default.
8. CLI and shell integration. --sources/--move, --install-shell/--uninstall-shell, SendTo and the
   HKCU menu registration are working; the redesign must keep the same entry points and window
   enumeration behavior.
9. Keyboard list navigation and drag-drop. Arrow/PageUp/PageDown/Delete and WM_DROPFILES work today
   (MainWindow.cpp:849-851, 1495-1545, 1614-1646); preserve them while adding the missing focus
   model.
10. Selftest and verification hooks. --selftest exercises real window create/resize/DPI/close and
    a real copy with SHA-256; --fail-render proves failure detection; the exit code folds renderer/
    shutdown failures (main.cpp; MainWindow.cpp:486-810). Keep these paths working.
11. Win7 SP1 compatibility and packaging. Static CRT, _WIN32_WINNT=0x0601, no post-Win7 link-time
    imports, one exe, no new DLLs, Direct2D 1.0/DirectWrite only (AGENTS.md invariants; DESIGN.md
    §5). No new dependencies, no new assets, no WebView/Chromium.
12. Existing CTest suite. Do not break tests/test_* or the headless harness while changing the
    renderer; add tests for new layout/token logic where possible.

## 5. Redesign direction implied by the evidence

Adopt/adapt from FastCopy (details in 01-fastcopy-binary-evidence.md §10):

- Menu bar with File/Option/Help; no JobMng, License, Defender, Font Settings.
- Source + DestDir as a top form, with a history dropdown or Browse; list below.
- A compact right options rail: mode (Copy/Move), overwrite policy, Verify, Buffer/Workers.
- One primary action plus Pause/Resume/Cancel; status strip with progress, speed, ETA, files.
- A left-nav settings dialog with pages and OK/Apply/Cancel; no hardware or license pages.
- One collapsible log/error pane; no triple RichEdit layout.
- A modern conflict dialog designed for SuperCopy (DESIGN.md §9), not Explorer's 2009 dialog.

Reject: JobMng, Include/Exclude, extended date/size filters, Diff/Sync modes, Post-Process,
License Manager, Defender exclusion, font selection, speed limiter, HDD mode, Estimate and
Start-at-once.

## 6. Verification plan for the redesign

1. Build with build.ps1 (or cmake + ctest) and run --selftest; it must exit 0 with no leftovers.
2. Run at 100%, 125%, 150% and 200% scaling (or a 200% VM) and capture:
   - main window at minimum size and at 1000x700 DIP;
   - settings dialog on a 1366x768 and a 1440x900 work area;
   - dark mode and high-contrast mode.
   Acceptance: destination, primary action, pause/cancel and status are visible at every size;
   no control overlaps; the settings footer is always visible.
3. Keyboard-only pass: Tab through every interactive surface, Space/Enter activates, Escape
   cancels, focus ring visible, no focus traps. Screen-reader pass with Narrator or Inspect.exe:
   every custom control has a name, role, state and value.
4. Contrast pass on the token table: text >= 4.5:1 (large text >= 3:1), non-text boundaries
   >= 3:1, focus indicator >= 3:1 against both adjacent colors.
5. Regression pass on the must-not-regress list: tray TaskbarCreated, no-sound balloons, close
   guard, settings JSON round-trip/backup, CLI/shell, worker isolation, selftest.
6. Compare the final IA against the FastCopy region map: every adopted region has a counterpart;
   every rejected feature has no dead UI.

## 7. Evidence hashes

| File | Bytes | SHA-256 |
|---|---:|---|
| evidence/fastcopy_help_menu.png | 63,817 | CD3D7C1F11D02B542946A0961CD4A4C15F9FF8B2DC129810C3CABDBB7CEFB561 |
| evidence/fastcopy_option_menu.png | 79,958 | D9CB94FB71DE611B167F08FF79351BB9FD948D3BC2CFAF521E908040453D6E05 |
| evidence/fastcopy_main_settings.png | 124,167 | 4B2B673CA8DCBFAFD0A81056E1750526E053600D0B8E3984E1B4D3F9E9D5564E |
| evidence/fastcopy_progress.png | 170,036 | CA8B6F6014B32C6DC68F6C25DD1FA5E4537B76947560B2CEE9D3FF92FADCC1AD |
| evidence/explorer_conflict_win7.png | 297,065 | D7EB54DA380B2B2D7C4CF97BECB65B4962CC155A10FA74C26039173A21EAE5A9 |
| evidence/supercopy_main_1000x700.png | 23,102 | 1402BA83DCF547AB6886001D183D6180BD7A982F47FA6CD62A553F50E70F86E3 |
| evidence/supercopy_main_1400x915.png | 26,532 | 643EBD1BDB714AC46D8A66F3959333A3E16924918E9AAB30BE30666753258ABC |
| evidence/supercopy_settings_728x450.png | 20,757 | 53DC55B4028FF264500BE04644D92C8E5FFD6F17B8C2DF44FA3BF24B79C40BA8 |
| evidence/supercopy_current_ui2.png | 18,628 | 6B474B360B219D9F8FA818A956B7FDF318E462FAB455DBC8F9C81163FC58F238 |

Dist exe: 521,216 bytes, SHA-256 3C544A3F0B963A96341BBA376BDB3D7BADE37AE8E2C2B4EF20D20C5115A9C26D.

## 8. Audit limitations

- The high-DPI capture was taken on a 1440x900 / 192-DPI host with PrintWindow. The exact reason the
  D2D content is 2x while the layout uses 1x DIP should be confirmed in the implementation task,
  but the user-visible clipping is reproduced in two captures and is a real defect.
- No automated UI automation was available; keyboard/UIA findings are code-level, not a full
  Narrator transcript.
- This audit did not modify source, tests, CMake or build outputs. It did run dist\SuperCopy.exe
  read-only, opened the modal settings dialog, and closed both windows.
