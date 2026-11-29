# 02 — SuperCopy UI design system and layout contract

> **Phase 2 Mandatory Design Contract (binding for all new & existing windows):**
> 1. **Fluent UI Everywhere:** Every application window, modal dialog, picker, popup, and native installer screen MUST use the Fluent design system (dark/light theme tokens, `DWMWCP_ROUND` rounded corners, `DWMWA_USE_IMMERSIVE_DARK_MODE` titlebars, `BS_OWNERDRAW` `draw_fluent_button`, and `DarkMode_Explorer` themed scrollbars). Never ship raw classic Win32 gray/white dialogs or unstyled scrollbars.
> 2. **Animations Required:** Every window, dialog, and interactive list action MUST include smooth, non-blocking animations (e.g. `AnimateWindow(AW_BLEND)` fade-in for dialogs, smooth eased transitions for list clear/remove/progress/tab changes), respecting the reduced-motion setting (`reduced_motion`).
> 3. **Auto-Scale & Per-Monitor DPI:** Every window and dialog MUST query its monitor DPI (`GetDpiForWindow` / `GetDeviceCaps(LOGPIXELSX)`), scale all layout metrics and fonts cleanly from DIPs across 100%–250% DPI, and respond to `WM_DPICHANGED` without clipping or overlapping controls.

Status: implementation contract for t3 (builder) and t4 (verification/review). This document is
normative where it gives an exact value, enum, formula or rectangle. It is based on
01-fastcopy-binary-evidence.md and 01-audit.md and was cross-checked against the current symbols in
src/ui/Renderer.h, src/ui/Renderer.cpp, src/ui/MainWindow.h, src/ui/MainWindow.cpp,
src/ui/SettingsDialog.h and src/ui/SettingsDialog.cpp. It does not change src/core and does not
promise any transfer feature that does not already exist.

## 0. V1 scope boundary (binding)

IN for this pass:
- Native menu bar and command row.
- Token layer: color, typography, spacing, radius, stroke, elevation, motion.
- Keyboard focus, activation, focus ring and keyboard reachability for every custom control.
- Visible rest/hover/pressed/disabled/selected/focus states.
- 100%, 125%, 150% and 200% scaling with one effective DPI and work-area reflow/scroll.
- Resizable and scrollable settings dialog (native Win32 controls, token typography/spacing/color).
- FastCopy information architecture adapted to SuperCopy's existing Copy/Move/Verify/ACL/workers/
  destination/log-path/update/shell features.

OUT for this pass (Phase 2, known gaps; do not build):
- Conflict/Ask UI. src/core supports ConflictPolicy::Ask but MainWindow.cpp:449/929/988 sets the
  conflict callback to nullptr. Do not expand src/core or add a conflict dialog in this pass.
- Activity log pane. The status strip detail line is the only run feedback.
- Dark mode. Dark tokens are defined as reserved slots only; v1 ships Light. No system dark-mode
  query, no DwmSetWindowAttribute.
- Full screen-reader UIA/MSAA tree. V1 targets keyboard and visual accessibility; native menu and
  EDIT keep the OS-provided behavior, but no custom UIA provider is required.
- Per-file granular byte progress. The list Progress column is coarse and may show an em dash.
- JobMng/Task Scheduler, Include/Exclude filters, Diff/Sync/Delete/Exist modes, Post-Process,
  License Manager, Defender exclusion, user font settings, speed limiter, HDD mode, Estimate,
  Start-at-once, separate progress window.
- Any new DLL, image, font file, icon set, animation engine or core API.

The progress and conflict images supplied with the task are Windows Explorer, not FastCopy. They
must not be copied as FastCopy IA. FastCopy dialog 2379 is only an OK/Cancel message box; the
provenance table in section 6 is binding.

## 1. Principles and what is explicitly not copied

1. **Task before chrome.** At every supported size, the destination field, the primary action, the
   status/progress strip and Pause/Resume/Cancel are visible without scrolling. The file list and
   options rail absorb the remaining height.
2. **FastCopy IA, Fluent surface.** Copy FastCopy's grouping (source/destination, mode, options,
   action/status) but not its 2010 GDI look, dense DLU grid or hidden overlapping controls.
3. **One primary action per state.** Idle: Copy (primary) and Move (secondary). Running: Pause or
   Resume (primary) and Cancel (danger outline). Copy/Move are not visible while running.
4. **Tokens, not literals.** No color, size, spacing or radius appears in a drawing function except
   through the tokens in section 2 and the layout formulas in section 4.
5. **Keyboard parity.** Every custom interaction has a focus target, a visible focus ring, a
   keyboard activation and a 32-DIP minimum hit target.
6. **Win7-safe D2D 1.0.** Solid brushes, rounded rectangles, text layouts and 1-2 DIP hard
   elevation only. No D2D 1.1 effects, no blur, no composition APIs, no new dependencies. The
   static CRT, one-exe packaging and Win7 SP1 target are unchanged.
7. **Honest state.** The UI never claims a feature that does not exist (no Listing, no log pane, no
   conflict options, no dark mode).

Not copied from FastCopy, with the reason:
- JobMng, Task Scheduler shortcut, License Manager, Defender exclusion: no SuperCopy core feature.
- Post-Process, sound, WebHook, shutdown: violates no-sound and no-command scope.
- Include/Exclude, extended date/size filters, 15 operation modes: out of v1 transfer scope.
- Speed trackbar, HDD mode, Estimate, Start-at-once, user font: no corresponding SuperCopy API or
  product need.
- 8-pt MS Shell Dlg 2, GetSysColor(COLOR_WINDOW) and the GDI GradientFill look: replaced by tokens.
- Fixed 231x319/294x238 DLU windows: replaced by the responsive grid in section 4.
- Overlapping PauseL/PauseO/Listing/Execute slots and overlapping ACL/AltStream/Wipe&Delete: replaced
  by explicit states and non-overlapping hit rectangles.

## 2. Tokens

All values are DIPs unless stated. A DIP is a device-independent pixel: at 96 DPI 1 DIP = 1 px; at
150% 1 DIP = 1.5 px. D2D draws in DIPs with the render target DPI set to the one effective DPI;
Win32 HWND rectangles use Px(dip) = lround(dip * dpi / 96).

### 2.1 Color

The table is the complete light palette. Dark values are reserved slots; v1 must not select them
from the system. High contrast is handled separately in section 5.4.

| Token | Light | Dark (reserved) | Role | Light contrast |
|---|---|---|---|---|
| canvas | #F3F3F3 | #1F1F1F | Window background behind cards and strips | — |
| surface | #FFFFFF | #2B2B2B | Cards, list, fields, status strip | 1.11:1 vs canvas |
| surfaceRaised | #FFFFFF | #323232 | Menus/tooltips that need a raised plane | 1.11:1 vs canvas |
| surfaceSunken | #EDEDED | #181818 | Segmented track, pressed secondary | — |
| surfaceHover | #F7F7F7 | #383838 | List row hover, subtle raised hover | 1.07:1 vs surface (decorative) |
| borderSubtle | #E1E1E1 | #3D3D3D | Dividers and non-interactive separators | 1.31:1 vs surface (decorative) |
| borderControl | #808080 | #8C8C8C | Interactive control boundaries | 3.95:1 vs surface; 3.37:1 vs sunken |
| textPrimary | #1B1B1B | #FFFFFF | Primary labels, rows, values | 17.22:1 vs surface |
| textSecondary | #5C5C5C | #C7C7C7 | Captions, metadata | 6.69:1 vs surface |
| textTertiary | #666666 | #A0A0A0 | Placeholder, helper text | 5.74:1 vs surface |
| textDisabled | #A6A6A6 | #6E6E6E | Disabled labels only | 2.43:1 (disabled exemption) |
| textOnAccent | #FFFFFF | #000000 | Text on accent/danger fills | 5.38:1 on accent |
| accent | #0F6CBD | #4CC2FF | Primary action, selection, progress | 5.38:1 vs surface |
| accentHover | #115EA3 | #6FD0FF | Primary hover | 6.66:1 vs surface |
| accentPressed | #0C3B5E | #2A9FD8 | Primary pressed | 11.65:1 vs surface |
| accentSubtle | #E5F1FB | #1B3A4B | Tertiary hover, selected nav background | accent text 4.69:1 |
| success | #107C10 | #6CCB5F | Done state | 5.37:1 vs surface |
| warning | #9D5D00 | #FCE100 | Paused state | 5.25:1 vs surface |
| danger | #C42B1C | #FF99A4 | Failed state, destructive outline | 5.66:1 vs surface |
| dangerHover | #A4262C | #FFB3BC | Danger hover | 7.26:1 vs white |
| dangerPressed | #8E1F1F | #E06C78 | Danger pressed | 8.88:1 vs white |
| selection | #CCE4F7 | #264F78 | List selection | selectionText 13.13:1 |
| selectionText | #1B1B1B | #FFFFFF | Text on selection | 13.13:1 |
| progressTrack | #E1E1E1 | #3D3D3D | Progress unfilled | 1.31:1 vs surface (decorative) |
| progressFill | #0F6CBD | #4CC2FF | Progress filled | 5.38:1 vs surface |
| progressPaused | #9D5D00 | #FCE100 | Progress while paused | 5.25:1 vs surface |
| focusOuter | #000000 | #FFFFFF | Outer focus ring | 18.93:1 vs canvas |
| focusInner | #FFFFFF | #000000 | Inner focus ring | 21.0:1 vs focusOuter |
| shadow | #000000 (10% alpha) | #000000 (35%) | Hard elevation shadow (elevation.1) | decorative |
| shadowStrong | #000000 (12% alpha) | #000000 (45%) | Hard elevation shadow (elevation.2) | decorative |
| scrim | #000000 (40% alpha) | #000000 (60%) | Native dialog owner dim (not used in v1) | decorative |
| transparent | #00000000 | #00000000 | Tertiary rest fill | — |

Rules:
- borderControl is the only border that may communicate an interactive boundary. borderSubtle is
  decorative and must not be the only boundary of a focusable control.
- Text on accent uses textOnAccent; never textPrimary on accent.
- Success/warning/danger are status colors, not decoration. They appear only in row state, progress
  paused/failed and the status detail.
- No gradient. The FastCopy GradientFill helper FUN_140058B80 is not copied; surfaces are flat with
  the elevation tokens below.
- Dark values are defined so a later theme switch does not change token names; v1 always calls
  ThemeMode::Light.

### 2.2 Typography

Family: "Segoe UI Variable Text" with "Segoe UI" fallback. Selection is by IDWriteFontCollection::
FindFamilyName; if the variable family is absent (Win7/8/8.1, some Win10 builds), create with Segoe
UI. Do not use IDWriteFontFallback (Win8.1+). The family check is a one-time initialization.

| Role | Size DIP | Line DIP | Weight | Use |
|---|---:|---:|---:|---|
| display | 20 | 24 | 600 | Empty-state title; settings page title |
| title | 16 | 20 | 600 | Settings section header; card/dialog heading |
| body | 14 | 18 | 400 | Base: labels, fields, rows, menu-independent text |
| bodyStrong | 14 | 18 | 600 | Buttons, selected segment, state line, primary values |
| caption | 12 | 16 | 400 | Metadata, helper text, status detail |
| captionStrong | 12 | 16 | 600 | Column headers, group labels, percentage |
| micro | 11 | 14 | 400 | Footnotes only; never body copy |

Rules:
- Only weights 400 and 600. Do not synthesize 700.
- Base is 14 DIP, not 13 or 8 pt. The old 13/11 DIP Renderer sizes are replaced.
- Numeric text (size, progress %, speed, ETA, file counts) uses tabular figures. Apply
  DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES through IDWriteTypography/IDWriteTextLayout when available;
  if the font rejects the feature, keep proportional digits. Never switch fonts for numerals.
- No text scaling setting; DPI scaling is the only scale. Minimum body is 14 DIP; micro 11 DIP is
  used only for non-essential footnotes and may be dropped at 200% if it would clip.
- Line spacing uses uniform line height from the table; no wrapping for buttons, fields, rows or
  menu labels. Empty-state body may wrap to two lines.

### 2.3 Spacing

| Token | DIP | Use |
|---|---:|---|
| space.1 | 4 | Icon/glyph inset, segment gap, tight stacked label |
| space.2 | 8 | Button gap, checkbox gap, group gap, list cell gap |
| space.3 | 12 | Field inner padding, card padding, column gap |
| space.4 | 16 | Window margin at compact; dialog padding; section gap |
| space.5 | 24 | Normal window margin; column gap; status padding |
| space.6 | 32 | Large separation; empty-state gap |

No other spacing values are allowed. A value not in this table must be composed from these tokens.

### 2.4 Radius

| Token | DIP | Use |
|---|---:|---|
| radius.sm | 4 | Checkbox box, segmented thumb, progress bar |
| radius.md | 6 | Buttons, fields, segments, stepper |
| radius.lg | 8 | Cards, list frame, settings page, dialogs |

Native menu/tray use OS radii and are not overridden. No pill radius.

### 2.5 Stroke

| Token | DIP | Use |
|---|---:|---|
| stroke.control | 1 | Button, field, checkbox, list, card boundary |
| stroke.divider | 1 | Header bottom, strip top, menu separator (native) |
| stroke.focus | 2 | Focus ring outer; inner is 1 DIP |
| stroke.selectedBar | 3 | Settings navigation selected bar |
| stroke.progress | 0 | Progress has no border; track/fill only |

D2D strokes are centered on the rectangle. Native HWND borders are not drawn by the app; the D2D
frame is painted around the EDIT.

### 2.6 Elevation

D2D 1.0 has no blur effect and no D2D 1.1 effects are allowed. Elevation is a hard offset shadow.

| Token | Offset | Color | Use |
|---|---|---|---|
| elevation.0 | none | none | Inline rows, fields, segmented track |
| elevation.1 | 0,2 DIP | shadow at 10% | Cards, list frame, options rail groups |
| elevation.2 | 0,4 DIP | shadowStrong at 12% | D2D popovers only (none in v1; reserved) |

Draw shadow first as a filled rounded rectangle at the same radius, offset down; then draw the card
surface and stroke. Do not draw a shadow around the native menu bar, tray menu, native settings
controls or the native EDIT. Native windows get the OS shadow.

### 2.7 Motion

| Token | Duration | Easing | Use |
|---|---:|---|---|
| motion.fast | 90 ms | cubic-bezier(0.2, 0, 0, 1) | Hover/pressed fill, focus fade |
| motion.normal | 150 ms | cubic-bezier(0.2, 0, 0, 1) | Selection fill, progress fill, state color |
| motion.slow | 200 ms | cubic-bezier(0.4, 0, 1, 1) | Empty-state content enter (D2D only) |
| motion.none | 0 ms | step | Reduced motion |

Rules:
- Read SPI_GETCLIENTAREAANIMATION (0x1042) at startup and on WM_SETTINGCHANGE. If the BOOL is FALSE,
  all durations become motion.none; progress and selection snap.
- D2D has no animation clock. Implement a single UI timer at 16 ms only while a transition is active;
  interpolate the scalar and invalidate. Stop the timer at the target value. Do not run a timer when
  idle.
- Only fill color, selection, progress and opacity/offset (0-2 DIP) animate. Geometry, text and hit
  rects never animate. Focus ring appears immediately (0 ms).
- No looping animation, spinner or shimmer. If progress total is unknown, show an empty track and
  "Calculating..." static text.

### 2.8 Dark-ready slots

Dark tokens in 2.1 are complete enough for a later switch, but v1:
- Defaults ThemeMode::Light in UiModel.
- Does not call ShouldAppsUseDarkMode/registry or DwmSetWindowAttribute.
- Does not expose a theme setting.
- Uses high contrast (5.4) when the system requests it; that is not dark mode.

## 3. Component contracts

All custom controls are D2D-drawn and hit-tested. The destination text input and the settings
dialog remain native Win32 controls for IME, text editing and OS behavior. Every custom control has
a 32-DIP minimum hit target, a visible focus state and a keyboard path.

Global states:
- rest: base tokens.
- hover: only when the pointer is over an enabled hit rect; motion.fast.
- pressed: mouse down or Space/Enter held on a focused control; motion.fast.
- disabled: textDisabled and no hit; no hover/pressed.
- focused: 2-DIP focusOuter ring outside the control plus 1-DIP focusInner inside the outer ring;
  never remove the ring when focus is visible.
- selected: selection fill or accent bar; independent of focus.

### 3.1 Native menu bar

Anatomy: a standard HMENU attached with SetMenu. File, Tools, Help; separators; no owner-draw.

Commands and IDs (add to MainWindow command routing):

    IDM_FILE_ADD_FILES      = 40001
    IDM_FILE_ADD_FOLDER     = 40002
    IDM_FILE_REMOVE         = 40003
    IDM_FILE_CLEAR          = 40004
    IDM_FILE_EXIT           = 40005
    IDM_TOOLS_SETTINGS      = 40101
    IDM_TOOLS_INSTALL_SHELL = 40102
    IDM_TOOLS_REMOVE_SHELL  = 40103
    IDM_HELP_CHECK_UPDATES  = 40201
    IDM_HELP_ABOUT          = 40202

Menu tree:
- File: "&Add Files...\tCtrl+O", "Add F&older...\tCtrl+Shift+O", separator, "&Remove\tDel",
  "C&lear", separator, "E&xit".
- Tools: "&Settings...\tCtrl+,", separator, "&Install Explorer menu", "&Remove Explorer menu".
- Help: "Check for &Updates...", separator, "&About SuperCopy...".

Dimensions: OS menu bar; the client origin moves down automatically; no DIP layout is assigned to the
menu. Do not draw a fake menu inside the D2D surface. The menu/tray use the OS menu font and metrics,
not the 14-DIP body token; this is an accepted native-control difference (8.3).

States: native enabled/disabled via EnableMenuItem; Remove disabled when no selection or running;
Clear disabled when empty or running; Add disabled while running. No checkmarks; no default item.

Content: short labels, mnemonics, no wrapping. About uses an icon-less MessageBox (MB_OK only) with the version from RT_VERSION 16/1; no new
dialog or asset and no notification sound. There is no Help file in v1.

Accessibility: the native menu provides keyboard navigation, mnemonics and high-contrast behavior.
The app must call DrawMenuBar after enabling/disabling while the window is visible.

Implementation: create in OnCreate before first layout; destroy in OnDestroy; route WM_COMMAND.
SetMenu changes the client height, so recompute the layout after SetMenu/DrawMenuBar.

### 3.2 Command row

Anatomy: one 44-DIP row at the top of the client, a 1-DIP divider at its bottom, four buttons and a
right-aligned selection summary.

| Element | 880x620 | 1120x760 | State rules |
|---|---|---|---|
| commandRow | 24,16,832,44 | 24,16,1072,44 | canvas background; divider y+43 |
| Add Files | 24,22,128,32 | 24,22,128,32 | secondary; disabled while running |
| Add Folder | 160,22,128,32 | 160,22,128,32 | secondary; disabled while running |
| Remove | 296,22,96,32 | 296,22,96,32 | tertiary; enabled only with selection and not running |
| Clear | 400,22,80,32 | 400,22,80,32 | tertiary; enabled only when list non-empty and not running |
| Selection summary | 496,22,360,32 | 496,22,600,32 | caption; right-aligned; no hit; ellipsis |

Content templates:
- Empty: "No items".
- One item: "1 item · 1.2 GB".
- Multi: "3 items · 1.2 GB" (if selection, "2 selected · 1.2 GB of 5.4 GB").
- Numeric parts use tabular figures.

States: each button follows 3.3. The summary is disabled-looking only when empty (textTertiary).

Content/truncation: buttons are single line, 14/600, ellipsis at width-32. Summary is 12/400, single
line, character ellipsis; tooltip shows the full count/size. No wrap.

Accessibility: tab order is Add Files, Add Folder, Remove, Clear, then destination. Space/Enter
activates; mnemonics are Alt+F/Alt+O for Add, Delete for Remove. 32-DIP height is the hit target.

Implementation: D2D; no child HWNDs. The selection summary is updated in BuildUiModel.

### 3.3 Buttons

Variants and exact colors:

| Variant | Rest fill/border/text | Hover | Pressed | Disabled |
|---|---|---|---|---|
| Primary | accent / accent / textOnAccent | accentHover / accentHover / textOnAccent | accentPressed / accentPressed / textOnAccent | surfaceSunken / borderSubtle / textDisabled |
| Secondary | surface / borderControl / textPrimary | surfaceSunken / borderControl / textPrimary | surfaceSunken / borderControl / textPrimary | surface / borderSubtle / textDisabled |
| Tertiary | transparent / transparent / textSecondary | accentSubtle / transparent / textPrimary | accentSubtle / transparent / textPrimary | transparent / transparent / textDisabled |
| Danger | danger / danger / textOnAccent | dangerHover / dangerHover / textOnAccent | dangerPressed / dangerPressed / textOnAccent | surfaceSunken / borderSubtle / textDisabled |

Sizes:
- Command/checkbox/settings buttons: 32 DIP high; min width 80; padding 16 horizontal.
- Primary actions (Copy/Move/Pause/Resume/Cancel): 36 DIP high; Copy 132, Move 112, Pause/Resume 112,
  Cancel 96; padding 16.
- Radius 6; stroke.control 1; focus ring 2 + 1; text 14/600; single line; ellipsis if needed.

States: rest/hover/pressed/disabled/focused. Hover only over an enabled hit rect; pressed only while
the pointer is inside; moving out cancels pressed. Focus ring is separate from border.

Content: exact labels "Add Files", "Add Folder", "Remove", "Clear", "Browse...", "Copy", "Move",
"Pause", "Resume", "Cancel", "Save", "Cancel" (settings). Do not use "OK" in settings. No icons in
v1; no new assets.

Accessibility: role push button; name equals label; disabled state; default action is Enter on the
focused button, Space activates; focus ring always visible. 32-DIP minimum target.

Implementation: DrawButton(rect, label, kind, state, focused, enabled). Primary uses
textOnAccent; danger uses filled red only for destructive confirmation (not for the status Cancel,
which uses secondary + danger text). Cancel in the status strip is Secondary with danger text so a
running copy cannot be lost by a stray Enter on a red default.

### 3.4 Text field and Browse

Anatomy: 96-DIP label column at x=24; field starts at x=132; 1-DIP border; radius 6; inner padding 12;
14-DIP text. Source field is a read-only two-line summary; destination is a native EDIT.

| Field | Rect at 880x620 | Rect at 1120x760 | Behavior |
|---|---|---|---|
| Source label | 24,68,96,56 | 24,68,96,56 | "Source" 14/600, vertically centered |
| Source field | 132,68,724,56 | 132,68,964,56 | read-only; line 1 "3 items · 1.2 GB" 14/600; line 2 "Drop files/folders or use Add Files" 12/400 tertiary; drop target; Enter opens Add Files |
| Dest label | 24,128,96,40 | 24,128,96,40 | "Destination" 14/600 |
| Dest field | 132,128,620,40 | 132,128,860,40 | native EDIT inside D2D frame; 14/400; placeholder "Choose a destination folder" |
| Browse | 760,128,96,40 | 1000,128,96,40 | secondary; text "Browse..."; opens folder picker |

States:
- rest: surface fill, borderControl 1.
- hover: surface fill, borderControl 1, cursor IBeam over EDIT / hand over Browse.
- focus: accent 2-DIP frame drawn around the field; native EDIT caret remains; no separate outer
  shadow. For the read-only source, a 2-DIP accent ring around the field.
- disabled: surfaceSunken, borderSubtle, textDisabled; no hit.
- invalid destination: danger 2-DIP border and a 12-DIP danger message in the status detail line.
  No extra inline row, so layout does not shift.

Content/truncation: destination uses the native EDIT horizontal scroll; no wrap; the D2D frame is
inset 2 DIP so the EDIT border is not visible. Source line 2 is optional and hidden at compact
width <760; at compact height the source field shows line 1 only (44-DIP field). Labels never wrap.
Placeholder uses textTertiary; it disappears on input.

Accessibility: native EDIT gives text editing, selection, IME and clipboard. Name it "Destination
folder"; Browse "Browse for destination folder"; source "Source summary". Tab reaches source,
destination, Browse. Ctrl+V paste goes to the focused EDIT. Full screen-reader tree is Phase 2.

Implementation: keep one native EDIT child with WS_TABSTOP (the current MainWindow.cpp:907-911
omits it), reposition with Px() using the same effective DPI; set font with
CreateFontW(-MulDiv(14,dpi,96), L"Segoe UI Variable Text" fallback "Segoe UI"); use
EM_SETCUEBANNER (Vista+) for the placeholder; WM_CTLCOLOREDIT uses surface/textPrimary. DragAcceptFiles
must be enabled on the EDIT as well as the window; a drop on the field fills the destination.

### 3.5 Checkbox

Anatomy: 20x20 box, radius 4, 1-DIP border, 8-DIP gap, 14-DIP label, 32-DIP row height. Entire row is
the hit target (>=32 high). No native BUTTON.

| State | Box | Glyph | Label |
|---|---|---|---|
| Unchecked rest | surface / borderControl | none | textPrimary |
| Unchecked hover | surface / accent | none | textPrimary |
| Checked rest | accent / accent | white check path | textPrimary |
| Checked hover | accentHover / accentHover | white check path | textPrimary |
| Pressed | accentPressed | white check path | textPrimary |
| Disabled | surfaceSunken / borderSubtle | textDisabled | textDisabled |
| Focused | as rest/checked + 2-DIP focus ring around the box | — | — |

Check path (20x20 box): polyline (5,10) → (8.5,13.5) → (15,6), stroke 2 DIP, round caps/joins,
color textOnAccent. No glyph font, no image.

States: checked/unchecked; hover/pressed/disabled/focus. Space toggles; Left/Right moves within a
2-column option group; no tri-state.

Content: label one line, 14/400, ellipsis at width-28; accessible name is the label with the
"Preserve" prefix where the visible label is shortened: "Verify", "Timestamps", "Attributes", "ACL"
map to "Verify after copy", "Preserve timestamps", "Preserve attributes", "Preserve ACL/owner".
No wrap.

Accessibility: role check box; state checked; Space; 32-DIP row; focus ring. Full screen reader tree
is Phase 2.

Implementation: DrawCheckbox(rect,label,checked,enabled,focused); the check path is code, not an
asset.

### 3.6 Segmented control

Anatomy: a 32-DIP-high container, radius 6, surfaceSunken fill, 1-DIP borderSubtle; equal-width
segments separated by 4-DIP gaps; selected thumb is surface, radius 4, 1-DIP borderControl; text
12-14 DIP.

| Use | Width | Segments | Text |
|---|---:|---|---|
| Transfer mode | 200 | 2 x 100 | "Copy", "Move" at 14/600 selected, 14/400 unselected |
| Overwrite policy | rail inner width (272 at 288 rail, 304 at 320 rail) | 3 equal | "Overwrite", "Skip", "Rename" at 12/600 selected, 12/400 unselected |

States: rest, hover (unselected textPrimary), pressed (accentSubtle), selected (surface thumb +
borderControl + textPrimary), disabled (textDisabled, no hit), focused (2-DIP focus ring around the
whole container). Selection is exclusive; no empty selection.

Content/truncation: single line; segment text 12/600 for policy (Overwrite is the longest at ~60 DIP in
a >=85-DIP segment); no ellipsis needed at 880. If a translation exceeds the segment, ellipsis and
tooltip; do not shrink below 12 DIP.

Accessibility: role radio group; Left/Right/Home/End changes selection; Space selects; each segment
is a 32-DIP target. Accessible names "Copy mode"/"Move mode", "Overwrite existing files"/"Skip
existing files"/"Rename new files".

Implementation: D2D; hit-test segment index; keyboard handled by MainWindow focus model.

### 3.7 Stepper

Anatomy: 128x32 DIP total: minus 32x32 (secondary), value 64x32 (surface, 1-DIP borderControl,
14/600 tabular, centered), plus 32x32 (secondary); radius 6 on the group; 8-DIP gap to the caption
"0 = Auto" at 12/400 secondary.

Glyphs: minus is a 12-DIP horizontal line centered in the 32x32 button; plus adds a 12-DIP vertical
line; both stroke 2 DIP textPrimary, no font glyph. States: minus disabled at value 0; plus disabled
at 32; hover/pressed per button; focus ring around the focused sub-button; value is not editable by
typing in v1. Keyboard: Up/Right +1, Down/Left -1,
Home 0, End 32, PageUp +8, PageDown -8. Display "Auto" at 0, "1".."32" otherwise.

Content: value text "Auto" or "N"; caption "0 = Auto" only when rail width >=288. Accessible role
spin button; name "Worker threads"; value "Auto"/N; 32-DIP targets.

Implementation: D2D; three hit rects; no native spin control.

### 3.8 File list with header columns

Frame: x=24, y=176, width=leftW, height=bodyH; surface fill, borderControl 1, radius 8, elevation.1.
Header 36 DIP; body = height-36; row 32 DIP; no per-row divider; header bottom divider 1 DIP
borderSubtle.

Columns:
- Width >=640: Name flexible, Size 88, State 96, Progress 120, gaps 12; inner padding 12.
- Width <640: Name flexible, Size 72, State 80, Progress 96, gaps 8; inner padding 12.
At 880 list width 520: Name 224, Size 72, State 80, Progress 96 (x: 36-260, 268-340, 348-428,
436-532).
At 1120 list width 728: Name 364, Size 88, State 96, Progress 120 (x: 36-400, 412-500, 512-608,
620-740).

Header: 12/600 textSecondary, y=header.y+10, height 16; labels "Name", "Size", "State", "Progress";
Size/Progress right-aligned, State left.

Rows:
- Height 32; name 14/400 textPrimary; size 12/400 tabular textSecondary right; state 12/600 colored.
- Directory rows use a trailing backslash in Name and Size "—". The 12-DIP code-drawn vector file/folder
  glyph is the approved exception to the former "no icon" wording: Renderer draws it with no image
  or glyph-font asset, 2-DIP stroke and token colors; it occupies kGlyphSize=12 and does not change
  row or column geometry. Progress cell: track 6 DIP + percent 12/600 tabular.
- Name text starts after the 12-DIP glyph at columns.name.left + 12; the glyph occupies the leading
  12 DIP of the Name cell. Ellipsis with U+2026; tooltip full path.
- Size: "1.2 GB", "—" for directories or unknown; tabular.
- State: "Pending", "Copying", "Paused", "Done", "Failed", "Skipped", "Cancelled"; color accent for
  Copying/Paused, success Done, danger Failed, textSecondary otherwise.
- Progress: if model progress >=0, track + "NN%"; if no granular value, "—". Progress cell is
  track width = cellW-36, height 6, x=cell.left, y=row.top+13; percent text x=cell.left+trackW+8,
  width 28, 12/600 tabular right. At 96-wide cell: 60+8+28; at 120: 84+8+28. Per-file granular
  bytes are Phase 2; the value is the existing coarse entry aggregate.
- Row states: rest surface; hover surfaceHover; selected selection; focused = 2-DIP focus ring drawn
  inside the row edges (inset 1) without changing fill; failed text danger.
- Selection: full-row fill selection; all selected-row text uses selectionText (13.13:1). The state
  semantic color is shown by a 3-DIP leading bar at the row left edge (accent/success/warning/
  danger); the bar must be >=3:1 against selection. This keeps text contrast independent of the
  state color and avoids accent-on-selection ambiguity.
- Hit target: whole row 32; click selects; Ctrl/Shift extends; double-click no action; wheel scrolls;
  keyboard Up/Down/Home/End/PageUp/PageDown; Delete removes.

Empty state:
- Header remains visible.
- Content area centered; max width 360; title 20/600 textPrimary "No items yet"; body 14/400
  textSecondary "Add files or folders, then choose a destination." (two lines max); buttons
  Add Files 128x32 primary, Add Folder 128x32 secondary, 8-DIP gap; y formula:
  titleY = body.y + max(24, (body.h - 160)/2); title 28; bodyY = titleY+32 (44 high); buttonY =
  bodyY+52 (32 high). Buttons centered horizontally.
- At body.h <160, hide body text and place title + buttons only; at body.h <96, show title only.
- No illustration, no icon.

Accessibility: one tab stop for the list; Up/Down changes selection; Home/End; PageUp/PageDown;
Ctrl+A not in v1; 32-DIP rows; focus ring. Full screen reader tree Phase 2.

Implementation: keep IRowSource; RowView adds sizeText/progressText/fullPath. Column rects in Layout.
Virtualize with visibleRows = floor(body.h/32).

### 3.9 Options rail groups

Rail: x=railX, y=176, width=railW (288 at 880, 320 at 1120), height=bodyH. Three cards, top-aligned,
8-DIP gap, no stretching.

| Group | Rect (880) | Rect (1120) | Content |
|---|---|---|---|
| Transfer | 568,176,288,128 | 776,176,320,128 | label "Transfer" 12/600 at +8; mode segmented 200x32 at +28; caption "If exists" 12/400 at +68; policy segmented innerWidth x32 at +88 |
| Copy options | 568,312,288,104 | 776,312,320,104 | label "Copy options" at +8; 2x2 checkboxes at +28 and +64; columns (innerW-8)/2 |
| Performance | 568,424,288,68 | 776,424,320,68 | label "Performance" at +8; stepper 128x32 at +28; caption "0 = Auto" 12/400 to the right |

Exact internal y:
- Transfer: label y+8 h16; mode y+28 h32; caption y+68 h16; policy y+88 h32; bottom 8.
- Copy options: label y+8 h16; row1 y+28 h32; row2 y+64 h32; bottom 8.
- Performance: label y+8 h16; stepper y+28 h32; bottom 8.
- Card padding 8; radius 8; surface; borderSubtle; elevation.1.
- Checkbox columns: x=rail.x+8 and x=rail.x+8+colW+8; colW=(railW-16-8)/2 =132 at 288, 148 at 320.
- Rail height 316 at min exactly equals bodyH; at default 456 the groups leave 140 DIP empty below.
  Do not stretch; empty space is intentional and keeps 32-DIP targets.

Scroll: only below 620 DIP height (compact). Viewport = bodyH; content 316; wheel over the rail
scrolls by 48 DIP; scrollbar 4 DIP at rail.right-6; scroll offset clamped 0..(316-bodyH). At 620 no
scroll.

States: group card no hover; checkboxes/segmented/stepper per their contracts. Focus order: mode,
policy, Verify, Timestamps, Attributes, ACL, workers minus, workers plus. Captions are not focusable.

Content: exact labels "Transfer", "Copy options", "Performance", "If exists", "Verify",
"Timestamps", "Attributes", "ACL", "0 = Auto". No icons.

Accessibility: see 3.6/3.7/3.5; the rail is a group with a label but not a tab stop.

Implementation: D2D; Layout exposes each rect; no scrolling at regular sizes.

### 3.10 Status/progress strip

Anatomy: full-width 104-DIP strip at the bottom, surface fill, 1-DIP borderSubtle top, 24-DIP inner
padding; left status area; right action cluster 300 DIP.

| Element | 880x620 | 1120x760 | Notes |
|---|---|---|---|
| strip | 0,500,880,104 | 0,640,1120,104 | bottom margin 16 |
| progress track | 24,520,452,8 | 24,660,692,8 | radius 4; fill progressFill/progressPaused/progressTrack |
| progress percent | 488,514,44,16 | 728,654,44,16 | 12/600 tabular right |
| state text | 24,536,508,24 | 24,676,748,24 | 14/600 |
| detail text | 24,562,508,18 | 24,702,748,18 | 12/400 secondary |
| action cluster | 556,534,300,36 | 796,674,300,36 | right aligned |
| Copy | 604,534,132,36 | 844,674,132,36 | idle only |
| Move | 744,534,112,36 | 984,674,112,36 | idle only |
| Pause/Resume | 640,534,112,36 | 880,674,112,36 | running/paused; mutually exclusive |
| Cancel | 760,534,96,36 | 1000,674,96,36 | running/paused; secondary + danger text |

Content:
- Idle: state "Ready"; detail "3 items · 1.2 GB" or "No items".
- Running: state "Copying" or "Moving"; detail template width >=600:
  "1.2 GB / 5.4 GB · 320 MB/s · 12 s remaining · 2/9 files"; width <600:
  "1.2/5.4 GB · 320 MB/s · 2/9". ETA moves to tooltip when omitted.
- Paused: state "Paused"; detail "1.2 GB / 5.4 GB · 2/9 files".
- Completed: state "Completed" or "Completed with N errors"; detail "9/9 files · 5.4 GB · 00:42".
- Failed: state "Failed"; detail "7/9 files · 2 failed"; progress fill danger.
- Cancelled: state "Cancelled"; detail "7/9 files · cancelled"; progress fill warning.
Numeric parts tabular; single line; ellipsis; tooltip full detail.

States: idle/running/paused/completed/failed/cancelled. Actions:
- Idle/completed/failed/cancelled: Copy + Move; Pause/Resume/Cancel hidden.
- Running: Pause + Cancel; Copy/Move hidden.
- Paused: Resume + Cancel; Copy/Move hidden.
Hit rects are disjoint and fixed per state; see table.

Accessibility: progress role value 0-100; state/detail text; actions 32-DIP min; keyboard focus order
continues from list to Copy/Move (or Pause/Resume/Cancel). Reduced motion snaps progress.
No live announcements (screen-reader tree Phase 2).

Implementation: D2D; no indeterminate animation; no log pane.

### 3.11 Settings dialog

Native Win32 top-level window; native controls for v1. Tokens are applied through fonts, spacing,
background/text colors where native controls allow it; the residual native-control difference is a
known limitation (section 8.3). Do not rewrite settings in D2D in this pass.

Anatomy: 760x560 DIP default, 640x420 DIP minimum, resizable (WS_THICKFRAME), title "SuperCopy
Settings"; left navigation 200 DIP; content page; 32-DIP footer button row pinned at the bottom.

| Region | Default 760x560 | Minimum 640x420 |
|---|---|---|
| window client | 760x560 | 640x420 |
| outer padding | 16 | 12 |
| nav | 16,16,200,488 | 12,12,180,340 |
| content page | 232,16,512,488 | 208,12,420,340 |
| footer | 16,512,728,32 | 12,376,616,32 |
| Restore defaults | 16,512,128,32 | 12,376,128,32 |
| Save | 648,512,96,32 | 532,376,96,32 |
| Cancel | 544,512,96,32 | 428,376,96,32 |

Correct footer math: footer inner width = W-32; Save 96 at W-16-96; Cancel 96 at Save.x-8-96.
At 760: Save x=648, Cancel x=544; footer y=560-16-32=512. At 640: Save x=532, Cancel x=428;
footer y=420-12-32=376. Use these exact values.

Nav items: 36 DIP high, 14/600; selected has accentSubtle fill and a 3-DIP accent left bar; hover
surfaceSunken; native focus rectangle for the list; text ellipsis. Pages: "General", "Transfer", "Behavior",
"Integration", "Updates", "Advanced". The page content is a child window with vertical scrolling;
use the native vertical scrollbar (SM_CXVSCROLL) and reduce the field width by its actual width;
wheel scrolls; footer is pinned and never scrolls.

Page form: label column 180 DIP; field column rest; row 40 DIP; gap 8; section header 20 DIP
(16/600); controls 32 DIP high; fonts 14 DIP body, 12 caption. Native EDIT/COMBOBOX/BUTTON.
Font family: use Segoe UI Variable Text when EnumFontFamiliesExW finds it, otherwise Segoe UI (the
same fallback rule as 2.2, implemented once and cached).
Labels: 180-DIP column, 14/400, wrap to at most two lines (36 DIP); if still too long, ellipsis and
tooltip. Fields stay 32 DIP high; no field grows with the label.
Rows:
- General: workers EDIT 64x32 (0 = Auto), buffer MiB EDIT 64x32, small-file KiB EDIT 64x32,
  default policy COMBOBOX 180x32.
- Transfer: retry count EDIT 64x32, network timeout seconds EDIT 96x32, verify CHECKBOX,
  preserve timestamps / preserve attributes CHECKBOXes.
- Behavior: minimize to tray / close to tray / notifications CHECKBOXes.
- Integration: Install Explorer menu BUTTON 180x32, Remove Explorer menu BUTTON 180x32, status STATIC.
- Updates: feed URL EDIT full width, check on startup CHECKBOX.
- Advanced: log path EDIT full width, log verbosity COMBOBOX 80x32, preserve ACL / preserve owner
  CHECKBOXes.
No Apply (current SettingsDialog has none). Footer: Restore defaults (secondary, 128x32), Save
(primary, 96x32), Cancel (secondary, 96x32). Restore defaults resets the controls to
Settings::Defaults without saving; Save is the only commit.
State: validation error text is 12/400 danger, x=Restore.right+8 to Cancel.left-8, one line with
ellipsis; no layout shift. Save is always enabled; validation errors keep the dialog open.

Resize/scroll: handle WM_GETMINMAXINFO, WM_SIZE, WM_DPICHANGED, WM_VSCROLL; clamp to work area. At
200% on a 1440x900 work area (720x450 DIP), the default 760x560 does not fit: clamp to
width = min(workW, max(640, min(760, workW-72))) = 648 and
height = min(workH, max(420, min(560, workH-45))) = 420, then scroll the page. Footer remains
visible. If the work area is smaller than 640x420, the same formula clamps to the work area and both
the page and nav scroll; never hide Save/Cancel.

Native-control residual: buttons/combos/checkboxes use OS theme metrics and system colors; the
dialog background/font/spacing use tokens. This differs from the D2D main surface; it is accepted
for v1 (no D2D settings rewrite).

### 3.12 Tray menu

Native popup menu, same items as current TrayIcon.cpp:
- "Open SuperCopy" (default)
- separator
- "Pause"/"Resume" (enabled only while running; label reflects state)
- "Cancel" (enabled only while running)
- separator
- "Settings..."
- "Check for Updates..."
- separator
- "Exit"

Dimensions: OS menu metrics; no custom draw; no icons. States: enabled/disabled as above; default
item Open; no checkmarks. Accessibility: native menu keyboard; high contrast. Implementation:
CreatePopupMenu/AppendMenu/TrackPopupMenu; do not add About/Help in v1 tray (menu bar has Help).
No new assets.

## 4. Main-window layout

### 4.1 DLU to DIP conversion and derivation from dialog 2331

FastCopy 2331 is a 231x319-DLU dialog with font MS Shell Dlg 2 8 pt (01-fastcopy-binary-evidence.md
§4.1). At 96 DPI the nominal dialog base units for that font are 6x13 px (confirm with MapDialogRect on
the target OS; the contract uses these nominal units only to derive proportions), so:

    DLU_X_DIP = 6 / 4 = 1.5
    DLU_Y_DIP = 13 / 8 = 1.625
    DIP_X = DLU_X * 1.5
    DIP_Y = DLU_Y * 1.625
    PX = lround(DIP * dpi / 96)

Key 2331 conversions (proportions, not a 1:1 copy):

| 2331 region | DLU | DIP at 96 | Proportion of 231x319 |
|---|---|---|---|
| Whole client | 231x319 | 346.5x518.4 | 100% |
| Source row | 4,3,33x14 + edit 40,4,185x20 | 6,4.9,49.5x22.75; edit 60,6.5,277.5x32.5 | edit 20 DLU high (6.3%) |
| DestDir row | 4,29,33x14 + combo 40,29,185x156 | 6,47.1,49.5x22.75; combo 60,47.1,277.5x253.5 | 49% high |
| Right rail | x147..225, 82 wide | x220.5..337.5, 123 wide | 35.5% wide |
| Left info/log | 4,48,140x84 | 6,78,210x136.5 | 60.6% wide |
| Actions | 37x14 / 35x14 | 55.5x22.75 / 52.5x22.75 | right edge |
| Bottom logs | 223x36 / 223x41 | 334.5x58.5 / 334.5x66.6 | 28.8% high |
| Main Settings 2333 | 294x238 | 441x386.75 | separate dialog |

The contract does not scale 346x518 to 1120x760 (that would magnify the 8-pt layout). It keeps the
IA proportions and replaces the dense 8-pt geometry with 14-DIP controls: the left log/info area
becomes the file list; the right 82-DLU rail becomes a 288/320-DIP options rail; the top source/
dest rows become a two-column form; the bottom log area becomes the action/status strip. The
resulting canvas is 1120x760 DIP default, 880x620 DIP minimum: 3.23x wider and 1.47x taller than
the nominal 346.5x518.4-DIP FastCopy client at 96 DPI.

### 4.2 Exact regular layout

The following table is normative at both acceptance sizes. All values are DIPs. The menu bar is
non-client and is not included in y coordinates. The client origin is (0,0).

| Region | 880x620 | 1120x760 | Notes |
|---|---|---|---|
| commandRow | 24,16,832,44 | 24,16,1072,44 | divider at bottom |
| source row | 24,68,832,56 | 24,68,1072,56 | label+field |
| destination row | 24,128,832,40 | 24,128,1072,40 | label+field+Browse |
| body top | 176 | 176 | — |
| list frame | 24,176,520,316 | 24,176,728,456 | left column |
| list header | 24,176,520,36 | 24,176,728,36 | header |
| list body | 24,212,520,280 | 24,212,728,420 | 8/13 rows of 32 |
| options rail | 568,176,288,316 | 776,176,320,456 | right column |
| Transfer group | 568,176,288,128 | 776,176,320,128 | card |
| Copy options group | 568,312,288,104 | 776,312,320,104 | card |
| Performance group | 568,424,288,68 | 776,424,320,68 | card |
| action/status strip | 0,500,880,104 | 0,640,1120,104 | bottom margin 16 |
| action cluster | 556,534,300,36 | 796,674,300,36 | idle/running states |
| Copy | 604,534,132,36 | 844,674,132,36 | idle only |
| Move | 744,534,112,36 | 984,674,112,36 | idle only |
| Pause/Resume | 640,534,112,36 | 880,674,112,36 | running/paused |
| Cancel | 760,534,96,36 | 1000,674,96,36 | running/paused |

The body height is H-304 (620-304=316; 760-304=456), because:
16 top + 44 command + 8 gap + 56 source + 4 gap + 40 destination + 8 gap + body + 8 gap + 104 strip
+ 16 bottom = H.
The left/right split is: content width = W-48; rail 288 if W<1040 else 320; gap 24; left = content -
rail - 24. At 880: 832-288-24=520. At 1120: 1072-320-24=728.

Exact field/command rects:

| Element | 880x620 | 1120x760 |
|---|---|---|
| Add Files | 24,22,128,32 | 24,22,128,32 |
| Add Folder | 160,22,128,32 | 160,22,128,32 |
| Remove | 296,22,96,32 | 296,22,96,32 |
| Clear | 400,22,80,32 | 400,22,80,32 |
| Selection summary | 496,22,360,32 | 496,22,600,32 |
| Source label | 24,68,96,56 | 24,68,96,56 |
| Source field | 132,68,724,56 | 132,68,964,56 |
| Destination label | 24,128,96,40 | 24,128,96,40 |
| Destination field | 132,128,620,40 | 132,128,860,40 |
| Browse | 760,128,96,40 | 1000,128,96,40 |
| Progress track | 24,520,452,8 | 24,660,692,8 |
| Progress percent | 488,514,44,16 | 728,654,44,16 |
| State text | 24,536,508,24 | 24,676,748,24 |
| Detail text | 24,562,508,18 | 24,702,748,18 |

Column rects:

| Column | 880 (list 520) | 1120 (list 728) |
|---|---|---|
| Name | 36..260 (224) | 36..400 (364) |
| Size | 268..340 (72) | 412..500 (88) |
| State | 348..428 (80) | 512..608 (96) |
| Progress | 436..532 (96) | 620..740 (120) |
| Header text y | 186, h16 | 186, h16 |
| First row y | 212, h32 | 212, h32 |

Empty-state formula:
- area = list body (24,212,520,280 / 24,212,728,420 minus 24 padding each side).
- title width 360, x = list.x + (list.w-360)/2; titleY = body.y + max(24, (body.h-160)/2);
  title h28; bodyY=titleY+32 h44; buttonY=bodyY+52 h32.
- Add Files x = center-136, w128; Add Folder x = center+8, w128; both h32.

### 4.3 State mapping for action cluster and FastCopy alternates

FastCopy has overlapping slots: Listing 3075 and PauseL 3099 overlap; Execute 1 and PauseO 3081
overlap (2331 rects). SuperCopy uses one explicit state, never overlapping hit rects.

| State | Visible actions (left to right) | Hit policy |
|---|---|---|
| Idle/Ready | Copy (primary), Move (secondary) | Copy/Move enabled iff list non-empty and destination valid |
| Running | Pause (primary), Cancel (secondary + danger text) | Pause enabled; Cancel enabled; Copy/Move hidden |
| Paused | Resume (primary), Cancel (secondary + danger text) | Resume enabled; Cancel enabled; Copy/Move hidden |
| Completed | Copy, Move | enabled per inputs |
| Failed | Copy, Move | enabled per inputs |
| Cancelled | Copy, Move | enabled per inputs |
| Empty/invalid | Copy, Move disabled | no hit; tooltip/status explains |

Mapping of FastCopy controls:
- Listing 3075: rejected; SuperCopy has no listing feature. Do not reserve a hidden hit rect.
- Execute 1: becomes Copy or Move depending on the mode segmented control, not two separate
  overlapping buttons.
- PauseL 3099 / PauseO 3081: become one Pause/Resume slot; only one exists at a time.
- ACL 3071: becomes the ACL checkbox in Copy options.
- AltStream 3072: rejected (no core option).
- Wipe&Delete 3073: rejected (no delete mode).
- Start at once 3074: rejected.
- Verify 3079: becomes Verify checkbox.
- NonStop 3012, Estimate 3063, speed 3103/3088, Buffer 3009, Command 3446: see section 6.
- The exact idle/running rects are in 4.2; only the rects for the current state are hit-tested,
  and no two visible buttons overlap. Hidden actions are not hit targets.

### 4.4 DPI contract

One effective DPI:
- EffectiveDpi(hwnd) is resolved once per window and stored as m_dpi. Priority: GetDpiForWindow
  (Win10 1607+, dynamically loaded), GetDpiForMonitor (Win8.1+, shcore.dll dynamically loaded),
  GetDeviceCaps(LOGPIXELSX) (Win7). If all fail, 96.
- The same m_dpi is passed to Renderer::OnDpiChanged and used by ComputeLayout and UpdateEditPosition.
  Never use 96 for layout while the renderer uses 192. Debug assert: renderer Dpi() == layoutDpi.
- WM_DPICHANGED updates m_dpi once, calls renderer.OnDpiChanged, recomputes layout, repositions the
  native EDIT and invalidates. WM_SETTINGCHANGE re-queries if the monitor DPI changed.
- Startup: create the window hidden, resolve DPI after the first monitor assignment, size with
  Px(), then show. Do not show a 1024x760 window and resize later.
- Px(dip) = lround(dip * dpi / 96) for HWND/native rects. D2D uses DIPs; the render target DPI is
  set to m_dpi. Hit-testing converts pixels to DIPs with the same m_dpi (Renderer::PixelToDip).
- 1120x760 is a design target. If it does not fit the work area, open at the largest size that does
  (regular while clientW>=880 and clientH>=620, compact otherwise); the body absorbs the missing
  height before any top or bottom region is clipped.

Scaled values:

| Value | 100% | 125% | 150% | 200% |
|---|---:|---:|---:|---:|
| default client 1120x760 | 1120x760 | 1400x950 | 1680x1140 | 2240x1520 |
| minimum 880x620 | 880x620 | 1100x775 | 1320x930 | 1760x1240 |
| margin 24 | 24 | 30 | 36 | 48 |
| command 44 | 44 | 55 | 66 | 88 |
| source 56 | 56 | 70 | 84 | 112 |
| destination 40 | 40 | 50 | 60 | 80 |
| body 456/316 | 456/316 | 570/395 | 684/474 | 912/632 |
| list 728/520 | 728/520 | 910/650 | 1092/780 | 1456/1040 |
| rail 320/288 | 320/288 | 400/360 | 480/432 | 640/576 |
| row 32 | 32 | 40 | 48 | 64 |
| strip 104 | 104 | 130 | 156 | 208 |

At 125%/150%/200%, native HWND rectangles use lround(Px); D2D keeps the DIP value and antialiases.
No font is manually scaled: the renderer DPI and the native font height both come from the same
m_dpi. A 1440x900 work area is 1152x720 DIP at 125% (regular, default height clamped to 720), 960x600
DIP at 150% (compact) and 720x450 DIP at 200% (compact). A 1920x1200 work area is 1280x800 DIP at
150% and can host the regular 1120x760 design.

### 4.5 Work area smaller than 880x620 and compact layout

Minimum:
- If work area is at least 880x620 DIP: minimum client = 880x620 DIP; enforce with
  WM_GETMINMAXINFO. Compute ptMinTrackSize with AdjustWindowRectEx for the actual window style,
  menu=TRUE and exStyle (do not add a guessed frame constant), using client 880x620 DIP scaled by
  the one effective DPI.
- If work area is smaller: work-area-aware minimum:
    minW = min(workW, max(640, workW - 80))
    minH = min(workH, max(400, workH - 80))
  Enforce that minimum; never create a window larger than the work area.
- compact = clientW < 880 or clientH < 620. tight = clientW < 640 or clientH < 400.

Compact geometry (normative for a 720x450 DIP client; on a 1440x900 work area at 200% the actual
client is about 720x420 after frame/menu, so apply the same formulas with H=420):

| Region | 720x450 |
|---|---|
| commandRow | 12,8,696,40 |
| Add Files | 12,12,112,32 |
| Add Folder | 132,12,112,32 |
| Remove | 252,12,80,32 |
| Clear | 340,12,64,32 |
| selection summary | hidden below 760 width |
| source row | 12,56,696,44 |
| source label | 12,56,96,44 |
| source field | 120,56,588,44 |
| destination row | 12,104,696,36 |
| destination label | 12,104,96,36 |
| destination field | 120,104,484,36 |
| Browse | 612,104,96,36 |
| body | 12,148,448,198 |
| list frame | 12,148,448,198 |
| list header | 12,148,448,32 |
| list body | 12,180,448,166 (5 rows) |
| options rail | 472,148,236,198 (scrolls) |
| action/status strip | 0,354,720,88 |
| progress track | 12,368,396,6 |
| progress percent | 420,362,44,16 |
| state text | 12,378,452,20 |
| detail text | 12,400,452,16 |
| action cluster | 476,382,232,32 |
| Copy | 500,382,104,32 |
| Move | 612,382,96,32 |
| Pause/Resume | 524,382,96,32 |
| Cancel | 628,382,80,32 |

Compact formulas: margin 12; command y=8,h=40; form y=56 with source h=44, gap 4, destination
h=36; body top=148; strip y=H-96,h=88,bottom margin 8; body=H-252; left width=W-24-236-12;
rail width=236; strip action cluster width=232 and status width=W-24-232-12. Tight (640x360)
keeps the same formulas: body = H-252 (360-252=108), list header 32,
list body 76 (2 rows), rail 236 wide, left 368, columns compact (Name 124, Size 64, State 72,
Progress 72, gaps 4), strip 88. Actions/status remain pinned. If body <64, list body clips and
scrolls; primary actions/status are never clipped.

Reflow rules:
- Pin command row and form at top; pin status strip at bottom; body absorbs remaining height.
- List and rail scroll internally when their content exceeds their viewport.
- Settings dialog clamps to work area and scrolls the page; footer pinned.
- Never let the destination field, Copy/Move, Pause/Resume/Cancel or status/progress be off-surface.

## 5. Accessibility targets and keyboard model

### 5.1 Contrast targets

- Normal text: >=4.5:1. Large text (>=18 DIP regular or >=14 DIP bold): >=3.0:1.
- Non-text control boundaries and focus indicators: >=3.0:1 against adjacent colors.
- The light palette in 2.1 meets these: textPrimary 17.22, textSecondary 6.69, textTertiary 5.74,
  borderControl 3.95 on surface/3.37 on sunken, accent 5.38, textOnAccent 5.38, selectionText
  13.13, focusOuter 18.93 vs canvas, focusInner 21.0 vs focusOuter.
- Disabled text is exempt from contrast but must not be used for information.

### 5.2 Hit targets

- Every interactive control has a >=32x32 DIP hit rect. List rows 32, checkboxes 32 row, segmented
  32, stepper 32, buttons 32/36, menu/tray OS metrics.
- Spacing between adjacent targets >=8 DIP where they are different actions; no overlapping hit
  rects in any state.

### 5.3 Keyboard model

Settings dialog: native tab order is nav, page controls top-to-bottom, then Restore defaults/Save/Cancel;
Esc cancels, Enter activates the default Save. This is not part of the main-window Tab order.

Main window focus order:
1. Menu bar (native F10/Alt; not in Tab order).
2. Command row: Add Files, Add Folder, Remove, Clear.
3. Source field, destination EDIT, Browse.
4. Options rail: mode, policy, Verify, Timestamps, Attributes, ACL, workers minus, workers plus.
5. File list (single tab stop).
6. Status actions: Copy, Move (idle) or Pause/Resume, Cancel (running).
7. Tray is not in the window Tab order.

Keys:
- Tab/Shift+Tab: move focus; F6/Shift+F6: cycle command row, form, rail, list, status (optional
  shortcut; Tab is sufficient).
- Enter/Space: activate focused button; Space toggles checkbox; Enter on source field opens Add Files;
  Enter in destination EDIT does nothing destructive (defaults to Copy only when focus is not in an
  EDIT).
- Arrow keys: move within segmented control, stepper, list; Left/Right within segments; Up/Down in
  list; Home/End; PageUp/PageDown.
- Delete: remove selected list items when list or Remove has focus; never while running.
- Ctrl+O: Add Files; Ctrl+Shift+O: Add Folder; Ctrl+,: Settings.
- Escape: close menu/dialog; never cancels a running copy. Cancel requires explicit focus + activation.
- Focus ring: 2-DIP focusOuter outside + 1-DIP focusInner for custom controls; visible whenever
  keyboard focus is in the window; never suppressed by mouse use after a key press. Native controls
  and the settings dialog use the OS focus rectangle, which is equally visible and must not be
  suppressed.
- Native EDIT keeps caret, selection, IME and clipboard; Tab exits the EDIT.

### 5.4 Reduced motion and high contrast

Reduced motion:
- Read SPI_GETCLIENTAREAANIMATION (0x1042); if FALSE, use motion.none for all transitions; progress
  snaps; no timer.
- Re-read on WM_SETTINGCHANGE.
- No essential information is conveyed only by motion.

High contrast:
- Read SPI_GETHIGHCONTRAST (0x0042). If the HIGHCONTRASTON flag is set, bypass the light palette:
  canvas/surface = COLOR_WINDOW, text = COLOR_WINDOWTEXT, border = COLOR_WINDOWFRAME,
  accent/selection = COLOR_HIGHLIGHT, textOnAccent/selectionText = COLOR_HIGHLIGHTTEXT,
  disabled = COLOR_GRAYTEXT, progressTrack = COLOR_3DSHADOW, progressFill = COLOR_HIGHLIGHT,
  success/warning/danger = COLOR_WINDOWTEXT. Focus ring = 2-DIP COLOR_HIGHLIGHT.
- Native menu/tray follow the system automatically.
- High contrast is not dark mode; do not enable dark tokens.

No sound: no PlaySound/MessageBeep, no MB_ICON in MessageBox, and every balloon uses NIIF_NOSOUND.
All feedback is visual (this is an existing invariant, not a new feature).

Known gap: full screen-reader UIA/MSAA tree is Phase 2. Native menu and EDIT expose their OS
behavior; custom controls are keyboard reachable but not fully announced. This must be listed in the
handoff as a known limitation, not claimed as complete.

## 6. FastCopy mapping and reference provenance

### 6.1 Reference provenance (binding)

| Image | What it is | FastCopy IA? | Use |
|---|---|---|---|
| evidence/fastcopy_help_menu.png | FastCopy 5.12 main window with Help menu open | YES | Menu 9500 Help items; main-window regions |
| evidence/fastcopy_option_menu.png | FastCopy 5.12 main window with Option menu and Post-Process submenu | YES | Menu 9500 Option/Post-Process |
| evidence/fastcopy_main_settings.png | FastCopy 5.12 Main Settings dialog 2333, page 601 | YES | Settings shell and page 601 |
| evidence/fastcopy_progress.png | Windows 11 Explorer copy dialog | NO | External visual reference only; not a FastCopy surface |
| evidence/explorer_conflict_win7.png | Windows 7 Explorer Copy File conflict dialog | NO | External visual reference only; conflict UI is OUT |
| evidence/supercopy_*.png | Current SuperCopy build | NO | Audit baseline only |

FastCopy 2379 is a 157x49 OK/Cancel message box; it is not the Explorer conflict dialog. The
progress/conflict images are excluded from the FastCopy mapping below.

### 6.2 FastCopy resource mapping

Resource IDs and offsets: menu 9500 at 0x12B208; dialog 2331 at 0x1242C8; 2333 at 0x1241C8; pages
601-614 at 0x125FD0...0x129C38 (01-fastcopy-binary-evidence.md §2-§5).

Decision key: ADOPT (same feature, redesigned surface), ADAPT (existing SuperCopy feature with a
new IA), PARTIAL (only a subset of the FastCopy page is in v1), REJECT (no v1 feature; "defer" is
still REJECT for this pass).

| FastCopy surface / ID | Decision | SuperCopy counterpart | Reason |
|---|---|---|---|
| File > Launch New FastCopy 0x7565 | REJECT | — | No multi-instance feature promised. |
| File > Open Log 0x754B | REJECT (defer) | — | SuperCopy has a log path setting but no log viewer/writer contract in v1; activity log pane is OUT. |
| File > Open LastFileLog 0x754F | REJECT | — | No file-log writer in v1. |
| File > FileLog History submenu | REJECT | — | No file-log history. |
| File > Open FastCopy Dir 0x7539 | REJECT | — | No FastCopy dir concept. |
| File > Save as Init Pos 0x7547 | REJECT (defer) | — | Window position persistence is not in v1; avoid a new settings surface. |
| File > Save as Init Size 0x7548 | REJECT (defer) | — | Window size persistence is not in v1. |
| File > Always Top Most 0x7559 | REJECT | — | No always-on-top need; native menu item would be new behavior. |
| File > Close 0x7533 | ADOPT | File > Exit | Existing ExitApplication. |
| JobMng: Add/Modify/Del Job 0x753D | REJECT | — | No job database in core. |
| Open Windows TaskScheduler 0x7554 | REJECT | — | No scheduler integration. |
| Option > Main Settings 0x7534 | ADOPT | Tools > Settings... | Existing SettingsDialog. |
| Post-Process 0x754A + dialog 2380 | REJECT | — | No sound/commands/shutdown; no-sound policy. |
| Font Settings 0x7550/0x7551 | REJECT | — | One UI font; no user font. |
| HDD mode 0x7540/0x7541/0x7542 | REJECT | — | No HDD group UI; core handles I/O. |
| Exclusion MS Defender 0x7568 | REJECT | — | No Defender feature. |
| Show Extended Filter 0x754C | REJECT | — | Filters out of scope. |
| Swap Source<->DestDir 0x7546 | REJECT | — | No swap workflow; would add state rules. |
| License Manager 0x7538 | REJECT | — | No license UI. |
| Elevate 0x7545 (dynamic) | REJECT | — | Manifest asInvoker; no elevation UI. |
| Help > Help 0x7536 | REJECT | — | No CHM shipped. |
| Help > Check Update 0x755C | ADOPT | Help > Check for Updates... | Existing Updater/check flow. |
| Help > Latest Version 0x753A | REJECT | — | No external URL action in v1. |
| Help > Support Forum 0x753B | REJECT | — | No external links. |
| Help > Opinions/impressions 0x753C | REJECT | — | No external links. |
| Help > About 0x7537 | ADAPT | Help > About SuperCopy... | Icon-less MessageBox using RT_VERSION; no new dialog/asset. |
| Source button 3000, edit 3046, arrows 3388/3387 | ADAPT | Command row Add Files/Add Folder + source summary field | Source becomes a list; history arrows rejected. |
| DestDir button 3001, combo 3003 | ADAPT | Destination field + Browse | Destination history rejected; native EDIT + folder picker. |
| Command button 3446 | ADAPT | Transfer mode segmented Copy/Move | Reject 15 modes; only existing Copy/Move. |
| Buffer value 3009 | ADAPT | Settings > Transfer > Buffer (MiB) | Existing buffer setting; do not put a clickable value on the rail. |
| Speed trackbar 3103 + label 3088 | REJECT | — | No speed limiter in core. |
| NonStop 3012 | REJECT | — | No NonStop option in current UI/core surface. |
| Verify 3079 | ADOPT | Copy options > Verify | Existing verify option. |
| Estimate 3063 | REJECT | — | No estimate feature. |
| Start at once 3074 | REJECT | — | No parallel-instance coordination UI. |
| ACL 3071 | ADOPT | Copy options > ACL | Existing preserveAcl option. |
| AltStream 3072 | REJECT | — | No alternate-stream option. |
| Wipe & Delete 3073 | REJECT | — | No delete mode. |
| Filter 3068, Include 3065, Exclude 3067, "..." 3450/3451, help 3386 | REJECT | — | Filters out of scope. |
| Extended filter 3154/3151/3155/3152 + labels 3149/3150/3153/3156 | REJECT | — | Date/size filters out of scope. |
| Listing 3075 | REJECT | — | No listing feature. |
| Execute 1 | ADOPT | Primary Copy/Move action | Existing StartOperation(Copy/Move). |
| PauseL 3099 / PauseO 3081 | ADAPT | Single Pause/Resume action | Explicit running/paused state; no overlap. |
| Left info/log 3017 | ADAPT | File list replaces left log area | The list is the primary content; behavior hint moves to source/destination helper text. |
| Log panes 3021/3023 + Error Log 3031/3032 | REJECT (defer) | Status detail error count only | Activity log pane is OUT; do not add a log pane. |
| Status statics 3020/3085 | ADAPT | Status strip state/detail | Existing progress/state strings. |
| Main Settings 2333 shell: nav 2263, OK 1, Apply 9, Cancel 2 | ADAPT | Settings nav + Save/Cancel | Existing SettingsDialog is modal Save/Cancel; Apply rejected as no apply semantics. |
| Page 601 Defaults | ADAPT | General/Transfer page | Verify/ACL adopted; Estimate/NonStop/AltStream/Wipe/speed/extended filter/Language/Related item rejected. |
| Page 602 I/O Settings | PARTIAL | Transfer page | Buffer setting adopted; overlap I/O, Low IO, SD, OS cache, directory fetch, large fetch rejected. |
| Page 603 Drive Settings | REJECT | — | No physical drive group UI. |
| Page 604 Parallel running | REJECT | — | No multi-instance coordination. |
| Page 605 Copy Options | PARTIAL | Transfer/Advanced | Verify/ACL accepted via other rows; skip-empty/same-parent/junction/shared/hardlink/timestamp tolerance/DST/preallocate rejected. |
| Page 606 Delete Options | REJECT | — | No delete mode. |
| Page 607 Log Settings | PARTIAL | Advanced | Log path/verbosity adopted; history counts/ACL/AltStream errors/file-log retention rejected (no log pane). |
| Page 608 Shell Extension | ADAPT | Integration page | Install/Remove adopted; submenu/hook D&D/confirm/auto-close/tasktray/move-no-overwrite rejected. |
| Page 609 At minimized | ADAPT | Behavior page | Minimize-to-tray/close-to-tray adopted; taskbar-instead-of-tray rejected. |
| Page 610 Misc Settings | PARTIAL | Behavior/Updates | Check updates/notifications adopted; MB/s, TransRate, info span, Ctrl-confirm, source-dir default, test mode, console rejected. |
| Page 611 Verify options | PARTIAL | Transfer page | Verify on/off adopted; perfect verify, hash mode UI, error actions, 1980 timestamp, verify info, 30-sec verify rejected. |
| Page 612 Move/Sync options | PARTIAL | Transfer page | Move overwrite adopted; Sync and move variants rejected. |
| Page 613 CPU Settings | REJECT | — | No CPU affinity UI. |
| Page 614 Mode customize | REJECT | — | No mode customization. |

## 7. Screenshot acceptance checklist

Each item is a real capture, not a mock. The verifier checks the client size, the exact regions from
section 4, no clipping/overlap, and the state rules.

| ID | Capture | Expected |
|---|---|---|
| A1 | 1120x760 DIP, 100%, empty | Menu bar File/Tools/Help; command row; source/destination; empty state; options rail groups; status "Ready" + "No items"; Copy/Move disabled; no scrollbars; no log pane. |
| A2 | 1120x760, 100%, 3 items incl. long path | Name ellipsis + tooltip; Size 88, State 96, Progress 120; selection summary correct; Remove/Clear enabled; Copy/Move enabled with valid destination. |
| A3 | 1120x760, 100%, running | Copy/Move hidden; Pause + Cancel visible; progress fill accent; state "Copying"; detail shows size/speed/ETA/files; no off-surface action. |
| A4 | 1120x760, 100%, paused | Resume + Cancel; progressPaused; state "Paused"; no Copy/Move. |
| A5 | 1120x760, 100%, completed with errors | Copy/Move visible; state "Completed with N errors"; detail count; failed rows danger; no log pane. |
| A6 | 880x620, 100%, 8 rows | Exact 4.2 rects; rail groups end at y=492; strip at y=500; no overlap; 8 rows. |
| A7 | 125% capture on a work area >=1120x760 DIP (e.g. 1600x1200) | Client 1400x950, all regions scaled per 4.4; native EDIT and D2D align; no 1-px drift at row hit boundaries. |
| A8 | 150% capture on 1920x1200 (1280x800 DIP work area) | Client 1680x1140; regions per 4.4; no clipped text/controls. |
| A9 | 200% capture on 2560x1600 (1280x800 DIP work area) | Client 2240x1520; all regions; actions/status visible. |
| A10 | 200% on a 1440x900 work area (compact client ~720x420) | Compact per 4.5 with H=420; destination, Copy/Move, Pause/Resume/Cancel and status visible without scrolling; rail/list scroll internally; no off-surface control. |
| A11 | Main-window work area smaller than 640x400 DIP | Work-area-aware min; primary actions/status pinned; list/rail scroll; no off-surface action. |
| A12 | Keyboard-only Tab pass | Focus ring on every custom control in 5.3 order; Space/Enter activates; Escape closes menu/dialog; no focus trap; native EDIT receives text. |
| A13 | Hover/pressed/disabled/selected states | Each button/checkbox/segment/row shows 3.3/3.5/3.6/3.8 states; no hover on disabled. |
| A14 | Settings 760x560, 100% | Nav 200; content page; Save/Cancel visible; 14-DIP body font; no clipping. |
| A15 | Settings 648x420 at 200% / work-area clamp | Window fits work area; page scrolls; nav visible; Save/Cancel pinned and visible. |
| A16 | Settings resize small/large | Footer pinned; page scroll; nav 180/200; no overlap; min enforced. |
| A17 | High contrast | System colors replace tokens; focus visible; text readable; no custom accent left. |
| A18 | Reduced motion | No transition/timer running; progress snaps; no looping animation. |
| A19 | Provenance check | Every reference image labeled per 6.1; progress/conflict images not used as FastCopy IA; no copied Explorer layout. |
| A20 | No new assets | No new image/font/DLL in the build; only Segoe UI Variable Text/Segoe UI; static CRT; Win7 SP1 build. |

Measurement tolerance: D2D rects +-1 DIP; native HWND rects +-1 px at 100%/150%; fonts must not be
scaled manually.

## 8. Deliberate departures from FastCopy

### 8.1 System colors -> token palette

FastCopy's WM_CTLCOLOR(0x138) handler FUN_140050180 uses GetSysColor(5) (COLOR_WINDOW) and a cached
solid brush (01-fastcopy-binary-evidence.md §9). SuperCopy uses the semantic light palette in 2.1;
system colors are used only in high contrast (5.4). This removes the system-gray panel look and
makes dark/high-contrast behavior explicit.

### 8.2 8-pt MS Shell Dlg 2 -> 14-DIP Segoe UI Variable Text

FastCopy 2331 uses MS Shell Dlg 2 8 pt (evidence §4.1); FUN_140040250 builds the default LOGFONT and
FUN_1400405E0 offers ChooseFontW, so the user can replace the font. SuperCopy uses Segoe UI
Variable Text with Segoe UI fallback at 14-DIP base (2.2); font selection is deliberately removed
because it breaks the token scale and Win7 layout. The fallback is a runtime family check, not a
new font file.

### 8.3 Standard Win32 controls -> themed D2D primitives

FastCopy is resource-driven (2331 has 45 controls; 2333/pages are native dialogs). SuperCopy draws
the command row, buttons, checkboxes, segmented controls, stepper, list, empty state, rail and
status strip with D2D. Exceptions: the destination EDIT remains native for IME/editing/accessibility,
and the settings dialog remains native (captain's v1 boundary). This is a deliberate hybrid. The
residual difference is explicit: native settings controls keep OS button/combobox/checkbox metrics
and the system theme, so their hover/pressed rendering is not identical to the D2D main surface;
the dialog background, fonts and spacing still follow section 2. This must not be "fixed" by a D2D
settings rewrite in this pass.

### 8.4 Fixed DLU dialog -> responsive DIP grid

FastCopy 2331 is 231x319 DLU and 2333 is 294x238 DLU (evidence §4-§5), fixed and dense. SuperCopy
uses 1120x760 DIP default, 880x620 DIP minimum, a responsive left/right split, compact mode at
720x450 DIP (200% on 1440x900) and a work-area-aware minimum (4.4/4.5). Native settings are
resizable and scrollable (3.11); the fixed 720x430-DIP settings failure from 01-audit.md is not
allowed to recur.

### 8.5 Hidden alternate controls -> explicit state model

FastCopy overlaps Listing 3075/PauseL 3099 and Execute 1/PauseO 3081, and overlaps ACL 3071/
Wipe&Delete 3073/AltStream 3072. FastCopy toggles the action button label in FUN_140047100; SuperCopy has one explicit state
(idle/running/paused/completed/failed/cancelled) with disjoint hit rects (4.3). Listing, AltStream and Wipe&Delete are rejected;
ACL is a checkbox; Pause/Resume is one slot; Copy/Move are mode actions.

### 8.6 GDI GradientFill -> flat D2D tokens

FastCopy's FUN_140058B80 calls GradientFill with a light-to-green gradient via msimg32.dll. SuperCopy
does not use gradients; it uses flat surfaces plus the hard elevation in 2.6. This removes the
msimg32 dependency and keeps the visual system consistent.

### 8.7 TDlg/TWin framework -> explicit Win32 window and layout

FastCopy's main window is a TDlg/TWin object constructed from dialog 0x91B by FUN_14003EFA0, and
CreateDialogParamW/FUN_140085290 dispatch through FUN_140086A20. SuperCopy uses an explicit
RegisterClassEx/CreateWindowExW window and a pure ComputeLayout function; this is the existing
architecture and is kept. The menu is a native HMENU rather than a drawn menu; the settings dialog
is a native resizable window rather than TDlg pages.

## 9. Additive Renderer/UiModel/Layout API changes

The following additions are additive and defaulted. Do not remove or rename existing fields,
enums or method signatures; t3 must compile with unchanged call sites.

### 9.1 Current symbols checked

| Current symbol | Disposition |
|---|---|
| Renderer.h UiHit (None..List) | Retained; append new values only |
| Layout (toolbar..advancedOpen, rowHeight, visibleRows) | Retained; new rects/fields appended; old fields may be zeroed or aliased |
| UiModel (destination..workers) | Retained; new strings/flags appended; old fields still populated |
| RowView (name,status,progress,isDirectory,selected) | Retained; sizeText/progressText/fullPath appended |
| IRowSource::GetRow(size_t, RowView&) const | Signature unchanged |
| kListContentInset / ListRowRect / ListRowFromY | Retained; t3 rebases rows on listBody but keeps the shared inset so draw and hit-test agree |
| Renderer::Draw(HWND,const Layout&,const UiModel&,const IRowSource&) | Signature unchanged |
| Renderer::Initialize/OnSize/OnDpiChanged/PixelToDip/Dpi/LastError | Signatures unchanged |
| MainWindow::GetRow | Signature unchanged; fills new RowView fields |
| MainWindow::ComputeLayout | Rewritten body; same private signature |
| SettingsDialog::Show(HWND,HINSTANCE,Settings&) | Add optional UINT parentDpi=0 at end |
| MainWindow.cpp current fixed 13/30-DIP metrics | Replaced by section 2/4; not an API break |

Existing Layout fields
(toolbar, addFiles, addFolder, removeButton, clearButton, listFrame, advanced*, destinationLabel,
destinationBox, browseButton, copyButton, moveButton, statusStrip, progressTrack, pauseButton,
resumeButton, cancelButton, rowHeight, visibleRows, advancedOpen) remain. New code may leave the
old fields zeroed or alias them to the new rects.

Add to Renderer.h near the existing enums:

    enum class ThemeMode { Light = 0, Dark = 1 };
    enum class ButtonKind { Primary = 0, Secondary = 1, Tertiary = 2, Danger = 3 };
    enum class UiState { Rest = 0, Hover = 1, Pressed = 2, Disabled = 3, Focused = 4 };

Extend UiHit after the existing List value (do not renumber existing values):

    SourceField,
    DestinationField,
    RailModeCopy,
    RailModeMove,
    RailPolicyOverwrite,
    RailPolicySkip,
    RailPolicyRename,
    RailVerify,
    RailTimestamps,
    RailAttributes,
    RailAcl,
    RailWorkersMinus,
    RailWorkersPlus,
    EmptyAddFiles,
    EmptyAddFolder

Existing UiHit values AddFiles, AddFolder, Remove, Clear, Browse, Copy, Move, Pause, Resume, Cancel,
Advanced*, List stay for compatibility. t3 may map Copy/Move to the new primary action and stop
using Advanced*.

Extend RowView with defaulted fields:

    std::wstring sizeText;      // "1.2 GB" or empty
    std::wstring progressText;  // "42%" or empty
    std::wstring fullPath;      // tooltip/accessibility; optional

Existing name, status, progress, isDirectory, selected stay. progress remains the coarse
0..1 value; progress < 0 means no progress cell.

Extend Layout with defaulted fields (all D2D1_RECT_F default to empty):

    D2D1_RECT_F commandRow{};
    D2D1_RECT_F sourceRow{}, sourceLabel{}, sourceField{};
    D2D1_RECT_F destinationRow{}, destinationLabel{}, destinationField{}, browseButton{};
    D2D1_RECT_F listHeader{}, listBody{};
    D2D1_RECT_F listHeaderName{}, listHeaderSize{}, listHeaderState{}, listHeaderProgress{};
    D2D1_RECT_F optionsRail{}, railTransfer{}, railMode{}, railPolicy{};
    D2D1_RECT_F railOptions{}, railVerify{}, railTimestamps{}, railAttributes{}, railAcl{};
    D2D1_RECT_F railPerformance{}, railWorkers{}, railWorkersMinus{}, railWorkersValue{},
                railWorkersPlus{};
    D2D1_RECT_F actionStrip{}, progressTrack{}, progressPercent{};
    D2D1_RECT_F stateText{}, detailText{};
    D2D1_RECT_F actionCopy{}, actionMove{}, actionPause{}, actionResume{}, actionCancel{};
    D2D1_RECT_F emptyState{}, emptyTitle{}, emptyBody{}, emptyAddFiles{}, emptyAddFolder{};
    float listHeaderHeight = 36.0f;
    float railWidth = 320.0f;
    float actionClusterWidth = 300.0f;
    float statusHeight = 104.0f;
    bool compact = false;
    bool tight = false;

Existing rowHeight (30.0f) is set to 32.0f by the new ComputeLayout; do not change the field type.
Existing visibleRows is computed from listBody height. Existing advanced* fields stay but are not
used by the new renderer.

Extend UiModel with defaulted fields:

    std::wstring sourceSummary;     // line 1
    std::wstring sourceHint;        // line 2; empty in compact
    std::wstring destinationHint;   // placeholder
    std::wstring selectionSummary;  // command row right text
    std::wstring progressDetail;    // status detail line
    std::wstring emptyTitle;        // "No items yet"
    std::wstring emptyBody;         // "Add files or folders, then choose a destination."
    ThemeMode theme = ThemeMode::Light;
    bool reducedMotion = false;
    bool highContrast = false;
    UiHit hovered = UiHit::None;
    UiHit focused = UiHit::None;
    bool focusVisible = false;
    bool destinationValid = true;

Existing destination, selectionText, statusText, speedText, etaText, stateText, itemCount, totalBytes,
progress01, running, paused, advancedOpen, advancedEnabled, rowCount, scrollOffset, canAdd,
canRemove, canClear, canBrowse, canStart, canPause, canResume, canCancel, hasVerify, hasTimestamps,
hasAttributes, hasAcl, policyIndex, workers stay. The new renderer may derive progressDetail from
statusText/speedText/etaText; t3 should keep both populated for compatibility.

Renderer additions (all optional):
- No signature changes to Initialize(), Draw(), OnSize(), OnDpiChanged(), ReleaseDeviceResources(),
  PixelToDip(), Dpi(), LastError(), HasError(), ClearError(), SetInjectedFailure(),
  ClearInjectedFailure().
- Theme/animation/high-contrast/focus/hover are read from UiModel, so no new Renderer methods are
  required. If t3 adds SetThemeMode/SetReducedMotion/SetHighContrast/SetHover/SetFocus, they must
  be defaulted and no-ops for old callers.

MainWindow additions (private, defaulted):
- UINT EffectiveDpi() const; // returns the one m_dpi used by renderer, layout and EDIT
- void RecomputeLayoutForCurrentDpi(); // one layout entry point
- void ApplyCompactMode(bool compact, bool tight);
- Menu command IDs in section 3.1.
- SettingsDialog::Show gains an optional parentDpi parameter:
    static bool Show(HWND owner, HINSTANCE instance, Settings& settings, UINT parentDpi = 0);
  parentDpi == 0 means QueryDialogDpi(owner); existing calls compile.

Build safety:
- New enum values append; no renumber.
- New struct fields are default-initialized; existing Layout{} / UiModel{} / RowView{} aggregate
  initialization stays valid and preserves defaults.
- Existing renderer functions may ignore new fields until t3 switches; old code still compiles.
- SettingsDialog::Show default parameter preserves old calls.
- No core headers, no new dependencies, no new assets.

## 10. Verification gates for t3/t4

1. Build with build.ps1; CTest green; --selftest exit 0; no leftovers.
2. Capture A1-A20 in section 7; fail on any off-surface destination/action/status at 100/125/150/200
   and at the 720x450 work-area case.
3. Instrument/assert one effective DPI: renderer.Dpi() == layoutDpi == Px source; no 96/actual mix.
4. Keyboard-only pass per 5.3; focus ring visible on every custom control; no mouse required.
5. Settings resize/scroll at 200%; Save/Cancel always visible; no clipped footer.
6. Contrast pass per 5.1; high contrast per 5.4; reduced motion per 5.4.
7. Provenance check per 6.1; no Explorer layout copied; no conflict/log/dark mode/per-file progress
   promised.
8. No new assets/DLLs; static CRT; Win7 SP1 build; D2D 1.0/DirectWrite only.

End of contract.
