# 04 — Fluent shell wiring (2026-11-16)

This note records the decisions that are not obvious from the code alone. It is the follow-up to
`03-verification.md`: that pass produced the Fluent visuals, this one makes them real.

## What changed in principle

1. **The shell is the only UI.** The Figma shell (caption + sidebar + dashboard + composer) is now
   the sole window content. Every control that is drawn has a handler, and every handler is reached
   from a drawn rectangle — the legacy form controls are only hit-testable while the composer page
   is open.
2. **No placeholder data.** `MainWindow::build_ui_model` fills every Fluent field from the engine
   (`CopyProgress`), the queue (`entries`), the settings, the enumerated volumes
   (`platform::drives::enumerate_drives`) or the session history. The demo strings of the first
   pass ("Project archive", "64%", "Samsung T7", …) are gone.
3. **The composer owns the copy workflow.** `+ New transfer` opens a sheet that lays the existing
   form / list / options rail out for the sheet's interior (`Layout::compute(inner_w, inner_h)`) and
   draws them through the same legacy draw calls with a translation. One layout, one hit test, one
   scroll model; nothing is duplicated.
4. **Custom frame.** `WM_NCCALCSIZE` returns 0 (clamped to the work area when maximised) and
   `WM_NCHITTEST` supplies the resize bands, the drag caption and the client area. The native menu
   bar is detached; the same `HMENU` is popped up from the hamburger, so every command id keeps its
   handler.
5. **Startup layer.** Shown once for an interactive launch, dismissed after the first successful
   frame and a 700 ms minimum (3 s hard cap so a hidden window cannot spin the timer forever). It is
   skipped for `/job=` runs and ended by `run_self_test`.

## Settings page (follow-up)

The settings window kept its native child controls (IME, MSAA and OS theming stay intact) but its
chrome now matches the shell:

- **Combo boxes are skinned.** Owner-drawing a combo only covers its *items*; the system still
  painted the classic white frame and square arrow button, which is what made the page look like
  the previous UI. `combo_subclass_proc` now answers `WM_PAINT`/`WM_ERASEBKGND` and draws the
  closed field itself: surface fill, 1-DIP border (accent when focused) and a chevron. Editable
  combos keep their `EDIT` child untouched — only the arrow strip and the outline are painted — so
  the text the child owns is never wiped. High contrast keeps the native painting.
- **Grouped rows.** `section_spans()` derives one rounded card per `FieldKind::Section`
  from the page's control records, so the page reads as grouped settings (the design's
  "Personalization" / "Startup & notifications" cards) instead of one long list.
- **Nav selection** no longer draws the classic dotted focus rectangle; the filled row plus the
  accent bar are the selection mark, and they stay visible under keyboard focus.

### Settings page, second pass (Windows 11 Settings layout)

The first pass grouped rows into section cards; the reference lays out **one card per setting row**
under a canvas-level section header, with a page title block. The page now follows that:

- `paint_page_heading()` draws the page title (26 DIP semibold) and a one-line subtitle from the
  seven `settings.page.*.desc` strings; pages start at `K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP`
  so the heading scrolls with the content.
- `DialogContext::row_cards` records one `(page, top, 48 DIP)` card per row builder; the page paints
  them, so every setting sits in its own rounded card (`K_ROW_HEIGHT_DIP = 52`).
- Rows follow the design's anatomy: the **label sits inside the card** at
  `K_ROW_CARD_PAD_DIP` and the **control is right-aligned** inside the same card
  (`layout_page_controls`), including check boxes — the checkbox moved to the row's right edge with
  its label on the left.
- Section headers are no longer card titles: `WM_CTLCOLORSTATIC` paints them on the canvas and
  gives row labels the card surface, so a header never shows as a surface strip across the canvas.
- The nav column gained the design's header block ("Settings" + subtitle) above its list.

## Deliberate exemption: splash copy

The startup layer keeps the design's text verbatim — `CORE`, `A little space for your next big
idea.`, `Getting things ready...` — **in English in every language**. This is the one exception to
the AGENTS.md rule that user-facing text lives in the six-table i18n data: it is brand copy, it is
on screen for under a second, and the approved design shows exactly those strings. Every other
Fluent string is translated through `i18n::tf` (a typed `[&str; 6]` table, so a missing language is
a compile error).

## Validation

- `cargo check --all-targets` — clean, no warnings.
- `tests/test_fluent_layout.rs` — six geometry guards (footer/queue/chart/caption/composer/splash)
  at 800×540, 880×620 and 1240×860. These exist because the first Fluent pass overlapped the
  sparkline with the Queue header and the footer with the last queue row.
- `cargo test --release --test test_i18n` — 6 passed.
- `cargo test --release --test test_settings_dialog_control_ids` — 8 passed.
- `cargo test --release --test test_cli_options` — 16 passed.

## Known limits of this pass

- The frame does not extend the DWM frame, so the window has no drop shadow of its own on systems
  where the shell does not draw one.
- History lists only transfers finished in the current session; it does not parse `transfer_log`
  files.
- The legacy `draw_form` / `draw_list` / `draw_options_rail` code remains the composer's renderer;
  it draws with the pre-Fluent tokens inside the sheet.

## 05 — Shell corrections after the first live QA pass (2026-11-17)

The first pass shipped a shell whose two most important controls did not do what they looked like:
the hamburger opened a 3-DIP-wide invisible popup (a Win32 *menu bar* was handed to
`TrackPopupMenu`), and the settings page opened blank (a `WS_CHILD` dialog built while hidden never
composited under the Direct2D window). This pass fixes both and reconnects the transfer workflow.

### The hamburger is a pane toggle; the app menu moved to `⋯`

- `Layout::compute_with_sidebar(width, height, dpi, sidebar_visible)` is the new entry point;
  `Layout::compute` keeps its signature and delegates with `true`. With the pane collapsed every
  `sidebar_*` rectangle is empty and the content column starts at 24 DIP, so drawing, hit-testing
  and the accessibility tree skip the pane without a second code path.
- The five top-level menus (`檔案 / 任務管理 / 傳輸模式 / 選項 / 說明`) live behind a `⋯` button in the
  title bar (`layout.app_menu_button`, 40×40 DIP, left of the caption cluster; F10 opens it).
- `create_menu_bar` now also builds a throw-away popup (`app_menu`) that holds the same five
  submenus; `open_app_menu` pops *that* instead of the bar. Command ids, enabled/checked state and
  every `WM_COMMAND` handler are unchanged.
- Native popups follow `uxtheme`'s preferred app mode: `apply_dark_menu_mode` resolves
  `SetPreferredAppMode` (ordinal 135) and `FlushMenuThemes` (ordinal 136) dynamically and ignores
  every failure, so older Windows keeps the system menu look instead of breaking.

### The settings page is an owned popup, not a `WS_CHILD` dialog

A child dialog under the Direct2D shell painted its own canvas and header but its page and controls
never reached the compositor — the first open showed the "settings" title over an empty page with
four faint footer-button rectangles, and only an unrelated input event made the content appear. It
is now created as `WS_POPUP` + `WS_EX_TOOLWINDOW` owned by the main window, positioned over the
shell's content area (`settings_content_rect_px` uses screen coordinates) and refreshed whenever the
shell moves, resizes, collapses the sidebar or is minimized.

The narrow-width overlap is fixed in `row_geometry`: the control column is sized first, the label
column takes what is left, and full-width fields start after the label. Row labels ellipsize
(`SS_ENDELLIPSIS`) instead of sliding underneath their combo box or switch.

### The composer (right-hand options rail and actions) is back

`composer_open` was only ever assigned `false` in the previous pass, so the whole transfer setup was
dead code. Now `新增傳輸` opens the composer sheet (empty state included), its close control and Esc
leave it, and `start_operation` closes it once the run is committed. `draw_fluent_main_window`
finally calls `draw_fluent_composer` when the model says it is open.

`TransformScope` used to reset the render target to the identity transform on drop, which discarded
the composer sheet's translation whenever a nested scope (the rail's scroll offset) ended — the
options rail was painted at window coordinates and clipped away to a sliver. The scope now saves and
restores the previous transform and composes with it.

### Text fixes

- The sidebar storage card shows two caption lines (`{} free` / `of {}`, new i18n keys) instead of
  truncating `215.6 GB 可用，共 1767.0 GB` mid-number.
- The footer's `{} active · {} queued` text is omitted below 900 DIP of content width, where it
  used to render as `0 個…`.

### Validation for this pass

- `cargo check --all-targets` — clean.
- New unit tests: `a_collapsed_sidebar_leaves_no_geometry_behind`,
  `the_overflow_button_never_collides_with_the_search_box`, and the settings row-geometry guard
  `a_narrow_row_keeps_the_whole_label_left_of_its_control`.
- Extended `tests/test_fluent_layout.rs`: `a_collapsed_sidebar_does_not_leave_a_pane_behind`,
  `the_overflow_button_stays_between_the_search_box_and_the_caption_cluster` (three sizes × both
  sidebar states).
- Live QA at 200% DPI (1552×1240): hamburger collapse/expand, `⋯` menu (dark, right-aligned),
  settings first open, settings with the sidebar collapsed, composer with the options rail, rail
  scroll, and window resize while settings is open.