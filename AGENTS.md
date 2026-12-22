# AGENTS.md — SuperCopy implementation guide

This file is the on-ramp for an agent (or human) implementing or extending SuperCopy.
The shipping implementation is **Rust** (Windows 10/11 SDK APIs through the `windows` crate);
`DESIGN.md` is the original C++ design and is kept for reference only.

## What this project is

A native Windows file copy/move tool (Win32 + Direct2D) shipped as one small, offline exe for
Windows 7 SP1 → Windows 11. The Rust implementation lives under `src/`:

- `src/core/` — UI-free copy engine, settings, scanners, protocols (FTP/FTPS, WebDAV, SFTP, NFSv3),
  relay, transfer log.
- `src/platform/` — Windows integration (shell verbs, tray, jobs/scheduler, drives, activation,
  updater, security, settings persistence).
- `src/ui/` — Direct2D main window, dialogs, theme, i18n (six languages).
- `tests/` — integration tests (`cargo test --test <name>`); unit tests live beside the code.

## Build commands

The canonical build is `build.ps1` (cargo build + tests + `dist\` packaging + checksums):

```powershell
.\build.ps1                              # build, test, package dist\SuperCopy.exe + checksums
.\build.ps1 -SkipTests                   # build + package only
cargo check --all-targets                # fast syntax/type check (no binaries) — use while working
cargo test --release --test <name>       # targeted integration test
cargo test --release --lib               # unit tests
cargo test --release --all-targets       # full suite — final gate only
cargo build --release
```

`CMakeLists.txt` and the C++ sources referenced by `DESIGN.md` are the original design, not the
shipping build. Do not run CMake/CTest for implementation work; use Cargo.

## Key invariants (do not break these)

1. **UI-free core:** `src/core/` must not create windows or touch UI threads; keep it unit-testable.
2. **No UI calls from worker threads** — all progress crosses via `PostMessage`.
3. **Scoped Windows sounds:** play Windows system sounds (`MessageBeep` / `MB_ICONWARNING` / `MB_ICONERROR`) for transfer notifications and warning/error action dialogs when the user's `play_sounds` setting is enabled; keep routine informational dialogs silent.
4. **One exe, offline:** no installer/runtime dependency for the copy path; Windows 7 SP1 APIs only
   unless a runtime guard is added.
5. **Honest UI:** a control whose setting the engine ignores must be disabled with a translated
   reason, and the settings/CLI inventory must stay at zero unexplained rows
   (`docs/settings-inert-inventory.md`, guarded by `tests/test_settings_dialog_control_ids.rs`).
6. **Fluent UI Everywhere:** every window, modal dialog, popup, and installer screen MUST follow
   Fluent dark/light theming (`DWMWA_USE_IMMERSIVE_DARK_MODE`, `DWMWCP_ROUND`, custom owner-drawn
   Fluent buttons/cards/scrollbars — never raw classic white Win32 controls in dark mode).
7. **Animations Required:** every window/dialog and interactive list action MUST include smooth
   Fluent animations (open/close transitions, hover/press states, Clear broom + airflow, Remove
   slide-out), respecting `reduced_motion`.
8. **Auto-Scale & Per-Monitor DPI:** every window/dialog MUST compute geometry in DIPs, query
   `GetDpiForWindow`, handle `WM_DPICHANGED`, rebuild DPI-scaled fonts, and clamp to the active
   monitor work area (100%–250% DPI).
9. **Win7 SP1 Dynamic Loading & CPU-Only Isolation:** Never statically import Win8+/Win10+ DLLs (`d3d11.dll`, `d3dcompiler_47.dll`, `dcomp.dll`) or call Win11-only `DwmSetWindowAttribute` values without an `RtlGetVersion` build `>= 22000` guard. Dynamically resolve them via `LoadLibraryW` + `GetProcAddress`, and keep `ComputeMode::Cpu` completely D3D11-free.
10. **Authentic Runtime Telemetry (DEV HUD):** Never derive HUD backend/adapter labels from live unsaved UI dropdowns or config enums alone, and never expose dead counters. Both Main and Settings DEV HUDs must read verified runtime state (actual initialized D2D tier, DXGI adapter description, latched startup mode, real atomic counters, and `std::env::consts::ARCH`).
11. **Animations Over Empty State:** Never `return` early when a list/history model is empty before rendering active row-removal or broom-clear animations; draw the empty-state card first, then paint animations on top.
12. **Double-Buffer Dirty-Rect Safety:** When using `IDXGISwapChain1::Present1` dirty rects (`dirty_rect_prev` ∪ `dirty_rect_curr`), treat `None` on either frame as a full-frame redraw (never clip a full repaint to a previous hover rect), and avoid per-frame COM brush/geometry allocations inside `on_paint`.
13. **No `WS_EX_COMPOSITED` or Synchronous `RDW_UPDATENOW` on Heavy Settings Pages:** Never apply `WS_EX_COMPOSITED` to `settings_dialog::context.page` (40+ child HWNDs cause severe software compositing lag on scroll/tab-switch), never call synchronous `RDW_UPDATENOW` on scroll, batch `switch_page` with `WM_SETREDRAW(0)/(1)`, and update only the touched controls on preset button clicks instead of running `apply_to_controls()` across all 9 pages.
14. **Blur Focused Inputs on Outside Click:** Windows and dialogs hosting native `EDIT` or `COMBOBOX` controls (MainWindow and Settings) must close open dropdowns and call `SetFocus(hwnd)` on `WM_LBUTTONDOWN` outside input controls so text boxes never stay stuck in edit mode.
15. **3-Mode Render Compliance for Auxiliary D2D Painters:** Every auxiliary `CreateDCRenderTarget` painter (`D2dUiPainter`, `SettingsPageFramebuffer`) must query `crate::platform::gpu_compute::compute_mode()` and use `D2D1_RENDER_TARGET_TYPE_SOFTWARE` in `ComputeMode::Cpu` (`D2D1_RENDER_TARGET_TYPE_DEFAULT` in `Gpu`/`Hybrid`) so `CPU Only` stays strictly hardware-GPU-free.
16. **Hide All Native Child HWNDs on Every Tab/Modal Transition (`DirectComposition` `topmost = false`):** Because SuperCopy uses a permanent `DirectComposition` swapchain with `topmost = false`, any visible `WS_CHILD` Win32 control (`EDIT`, `settings_inline_edit`, `lan_ws.manual_edit`, `site_ws.*_edit`, `path_edit`, `filter_edit`) composites *above* the D2D visual and ghosts across other tabs if not explicitly hidden. Every `navigate_to()`, modal open/close, and composer toggle MUST call `update_workspace_edits_position()` and hide all non-active tab child HWNDs.
17. **Never Reset `palette_colors` Inside `ensure_brushes()`:** `Renderer::ensure_brushes()` must construct `ID2D1SolidColorBrush` objects strictly from the current `self.palette_colors` array and NEVER overwrite `self.palette_colors` with `make_light_palette()` / `make_dark_palette()`. Otherwise any `set_accent_color()` or `apply_style_config()` call that sets `brushes_ready = false` is immediately erased on the next frame.
18. **True Win11 System Backdrop Transparency (`Mica` / `Mica Alt` / `Acrylic`):** When `uses_composition_alpha` is active for a Win11 system backdrop, clear the D2D target to `(0, 0, 0, 0)` without painting an opaque canvas veil over DWM's own backdrop tint, and render sidebar/card surfaces with translucent alpha driven by `glass_surface_opacity` so the live desktop wallpaper (Mica/Mica Alt) or behind-window blur (Acrylic) remains visibly clear.

## Conventions

- Rust 2021, wide (`PWSTR`/UTF-16) Win32 APIs, RAII handles, `std::sync::atomic` for cancel and
  `HANDLE` events for pause.
- Unit tests live beside the code; integration tests live in `tests/` and use the public API.
- Do not add a `cargo` binary build to a syntax check; use `cargo check --all-targets`.
- Keep user-facing text in `src/ui/i18n.rs`; new keys need all six language tables (guarded by
  `tests/test_i18n.rs`).

## Definition of done

A change is done when `cargo check --all-targets` is clean, the targeted tests for the touched
files pass (`cargo test --release --test <name>` / a single unit test), `build.ps1` succeeds, and
the change satisfies the relevant DESIGN.md acceptance criteria without breaking the invariants
above. The full 500-test suite runs only in the final verification gate.
