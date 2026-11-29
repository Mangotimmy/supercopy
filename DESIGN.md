
# SuperCopy — Design & Build Spec

> Native C++ (Win32 + Direct2D) lite file **copy & move** tool, inspired by FastCopy / RoboCopy.
> Version 1.0 — the contract for the implementing agent. Read this before writing any code.

## 1. Overview

SuperCopy is a small, fast, GPU-rendered Windows file **copy and move** utility. It targets a
single native executable that runs from Windows 7 SP1 up to Windows 11 with **nothing installed**
(no runtime, no redistributable, works offline) and stays **under 30 MB** (realistically 2–10 MB).

It is "lite" in feature scope (copy + move as the core, plus an updater) but "high-I/O" in
engineering: bounded parallel workers, chunked streaming, pause/resume/cancel, live speed + ETA.

### Non-goals (deliberately out of scope for v1)
- Synchronization / backup / scheduler / checksum database.
- Per-file multi-threaded split copy (FastCopy-style "split by size").
- Code signing certificate (documented as a future item).
- x86 (32-bit) or ARM64 builds (documented as optional add-ons).

## 2. Requirements traceability

| Requirement (from brief) | Decision | Where |
|---|---|---|
| lts parallel code | C++17, bounded worker pool + condition-variable queue + cancellation; stable, maintainable patterns | §7 |
| multi function | Copy + Move (+ optional Verify) | §7 |
| follow Windows permission | Inherit destination ACL on copy; preserve attributes/timestamps; optional ACL/owner via elevation; same-volume move keeps ACL | §8 |
| settings page | Direct2D settings dialog, persisted to JSON | §12 |
| no extra runtime | Static CRT (`/MT`), OS-provided Direct2D/DirectWrite/shell | §5 |
| shell options for Explorer | HKCU context-menu entries + SendTo shortcut | §10 |
| UI easy to use | Simple main window, big Copy/Move buttons, selection bar | §14 |
| complete copy/move, high I/O | Chunked `ReadFile`/`WriteFile` + `FILE_FLAG_SEQUENTIAL_SCAN` | §7 |
| transfer speed view | Rolling 1 s speed + ETA in status strip | §7, §14 |
| no hang | All I/O on workers; virtualized list; ≤20 Hz UI updates | §7, §14 |
| can pause | Per-chunk pause event (per-job + global) | §7 |
| SMB / NFS / online drive | Ordinary paths + retry-with-backoff; no special protocol | §15 |
| same-name replace | Overwrite / Skip / Rename / Ask policy | §9 |
| no sound warning | Visual-only prompts and notifications | §9, §11, §14 |
| tray | `Shell_NotifyIcon` + popup menu | §11 |
| warning on close while running | `WM_CLOSE` guard dialog | §11 |
| low GPU, render on GPU (Direct2D) | Direct2D 1.0 + DirectWrite for all primary surfaces | §14 |
| don't concern high memory/CPU | Buffered I/O + optional hashing allowed | §7 |
| other PC, no runtime, no internet | Static CRT, fully offline | §5 |
| below 30 MB | Native binary, static link, no bundled runtimes | §5 |
| Win7/8 + new Windows | One build, `_WIN32_WINNT=0x0601` | §5 |
| update check + downloader | WinHTTP + SHA-256 verify + self-replace | §13 |
| GitHub + Actions + one-click push | `.github/workflows/ci.yml`, `build.ps1`, user PS1 | §16 |

## 3. Stack and rationale

- **Language:** C++17 (MSVC 2022). Use the standard library and Win32 API only.
- **Build:** CMake + MSVC (works locally and on GitHub's `windows-latest` runner).
- **Windowing:** raw Win32 (`RegisterClassEx`, `CreateWindowEx`, `GetMessage` loop). No GUI framework.
- **Rendering:** **Direct2D 1.0** (`ID2D1HwndRenderTarget`) + **DirectWrite** for text. This is the literal
  "render on GPU like Direct2D" requirement; GPU-composited, idle GPU ~0%.
  - Direct2D 1.0 is chosen over 1.1 so the same binary runs on Win7 SP1 (see §5 caveat).
- **Tray:** `Shell_NotifyIcon` (shell32).
- **JSON:** `nlohmann/json` (header-only, compiled in — no runtime DLL).
- **Tests:** `Catch2` (header-only).
- **Why native C++:** it is the only option that satisfies **all** of: <30 MB, no runtime, offline,
  Direct2D GPU rendering, and one build for Win7 SP1 → Win11. Self-contained .NET cannot go under
  30 MB (its runtime alone is ~60–80 MB), and WinUI 3 cannot run on Win7/8.

## 4. One-time developer prerequisites

Install on the build machine (this machine has none of these today):
- **MSVC 2022 Build Tools** with the C++ workload:
  `winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64"`
- **CMake** (ships with VS Build Tools, or `winget install Kitware.CMake`).

GitHub Actions already has MSVC + CMake on `windows-latest`.

## 5. Build and deployment (offline, no runtime, <30 MB)

- Compile with the **static CRT**: `/MT` (Release) — `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded`.
  This removes the VC++ redistributable dependency: one exe, nothing to install.
- Define `_WIN32_WINNT=0x0601` (Windows 7 SP1 minimum) so one binary runs Win7 SP1 → Win11.
- Result: a single `SuperCopy.exe` (~2–10 MB), fully offline.
- **Win7 caveat:** Direct2D on Win7 requires **Platform Update KB2670838** (installed by Windows Update
  on virtually all Win7 SP1 machines). Win8+ ships Direct2D. Document this in README; treat Win7 as
  best-effort (EOL OS).
- **Unsigned-exe caveat:** SmartScreen will warn "Windows protected your PC" on other machines;
  the user clicks "More info → Run anyway". Future work: code-signing certificate.
- **Do not use `PublishTrimmed`-style trimming** (N/A here) and do not add third-party runtime DLLs.
  Header-only libraries are fine because they compile in.

## 6. Architecture

Three layers, UI-free core:

```
src/core/   pure logic, no windows/UI includes — unit-testable
src/ui/     Win32 + Direct2D: windows, renderer, tray, dialogs
src/main.cpp  WinMain + message loop; wires ui -> core
```

Data flow for a copy job:

```
UI collects JobItem[]  ->  CopyEngine::Enqueue(jobs, options)
     -> bounded worker threads consume a JobQueue (condition_variable)
     -> each worker streams chunks (ReadFile/WriteFile), honors pause event + cancel flag
     -> posts throttled ProgressEvent (PostMessage) to the UI thread
     -> Direct2D redraws list rows, progress bar, speed, ETA
```

Key types (in `src/core/`):

```cpp
enum class JobKind  { Copy, Move };
enum class ItemState{ Pending, Queued, Copying, Paused, Done, Failed, Skipped };
struct JobItem { std::wstring source, destination; uint64_t size; JobKind kind; };
enum class ConflictPolicy { Overwrite, Skip, Rename, Ask };
struct CopyOptions {
  int        workers;          // default = hardware_concurrency(), clamp 1..32
  size_t     bufferBytes;      // default 1 MiB (clamp 256 KiB..16 MiB)
  size_t     smallFileBytes;   // default 256 KiB -> use CopyFileEx fast path
  ConflictPolicy conflict;
  bool       verify;           // CRC32/SHA-1 compare after write
  int        retryCount;       // default 3
  bool       preserveAcl;      // optional, needs elevation
  bool       preserveOwner;    // optional, needs elevation
  bool       preserveTimestamps; // default true
  bool       preserveAttributes; // default true
};
class CopyEngine { /* Enqueue, PauseAll, ResumeAll, CancelAll, progress callback */ };
class Updater { /* CheckForUpdate, DownloadUpdate, VerifySha256 */ };
```

## 7. Copy / Move engine (the core)

### 7.1 Parallelism
- A fixed pool of **worker threads** (default `std::thread::hardware_concurrency()`, user-adjustable
  1–32) consumes `JobItem`s from a thread-safe queue (`std::mutex` + `std::condition_variable`).
- Parallel across **files**, single-threaded streaming **per file**. No per-file split (keeps the app
  "lite", avoids file fragmentation and cloud/placeholder problems).

### 7.2 Buffered streaming (enables pause + progress + speed)
- Open source with `FILE_FLAG_SEQUENTIAL_SCAN`; open destination with
  `FILE_FLAG_SEQUENTIAL_SCAN`; copy in `bufferBytes` chunks in a manual loop:
```cpp
for (;;) {
  WaitForPauseIfNeeded(pauseEvent);        // blocks while paused
  if (cancelFlag) { cleanup; break; }
  ReadFile(src, buf, bufSize, &read, nullptr);
  if (read == 0) break;
  WriteFile(dst, buf, read, &written, nullptr);
  bytesDone += written;
  // throttle: report progress at most every 50 ms
}
```
- Optional advanced path (documented, not default): `FILE_FLAG_NO_BUFFERING` with sector-aligned
  buffers for maximum throughput on local disks (FastCopy-style). Keep behind a setting.

### 7.3 Small-file fast path
- Files smaller than `smallFileBytes` use `CopyFileEx` in one call. Pause/cancel then only takes
  effect **between** files, which is acceptable.

### 7.4 Move semantics
- **Same volume:** `MoveFileExW(src, dst, MOVEFILE_REPLACE_EXISTING)` — an instant rename that
  natively preserves ACLs, attributes, and timestamps (no data copy).
- **Cross volume:** copy (per §7.2) → optional verify → `DeleteFileW(src)`.

### 7.5 Pause / Resume / Cancel
- **Pause:** one `HANDLE` auto-reset event per job plus a global event; check before each chunk
  (see §7.2). Per-job pause and Pause-All both honored.
- **Cancel:** `std::atomic<bool>` per job + global; checked per chunk; on cancel, delete the partial
  destination file and mark the item `Failed` (reason: cancelled).

### 7.6 Progress, speed, ETA
- Track bytes per file and aggregate totals. Speed = bytes copied in a rolling 1-second window.
  ETA = remaining bytes / current speed. Post a `ProgressEvent` to the UI thread **at most every
  50 ms** (≈20 Hz) to avoid flooding and to keep the UI thread free (no hang).

### 7.7 Verify (optional)
- Always verify the final file **size** after copy. Optionally compute CRC32 or SHA-1 (configurable)
  and compare source vs destination; hash on the worker thread. CPU cost is acceptable by design.

## 8. Windows permissions and metadata

Preserve flags mirror RoboCopy's `/COPY` model: **data + attributes + timestamps by default**;
**security (ACL) / owner / auditing optional and require elevation**.

- **Copy / cross-volume move:** the new file **inherits the destination folder's ACL** (the correct
  Windows default — this is what Explorer does). After writing, restore:
  - attributes via `SetFileAttributesW`,
  - creation / last-write / last-access times via `SetFileTime`.
- **Same-volume move:** `MoveFileExW` preserves everything natively — do nothing extra.
- **ACL/owner restore (when `preserveAcl`/`preserveOwner` on):** `GetNamedSecurityInfoW` →
  `SetNamedSecurityInfoW` (advapi32). Best-effort: if it fails (no privilege), keep the inherited
  ACL and log the failure; never abort the copy.
- **Read-only/hidden/system sources:** clear `FILE_ATTRIBUTE_READONLY` before overwrite, re-apply
  attributes after.
- **Manifest:** `requestedExecutionLevel=asInvoker`. Elevation is only surfaced as an optional
  "Run as admin" hint when the user enables ACL/owner preservation. Never elevate silently.

## 9. Conflict (same-name) handling

- Per-job and global `ConflictPolicy`: **Overwrite | Skip | Rename | Ask** (default = Ask).
- **Rename** auto-generates `name (1).ext`, `name (2).ext`, …
- **Ask** shows a non-modal dialog with: target exists info (size + date), actions (Overwrite / Skip /
  Rename), and an "Apply to all" checkbox.
- **No sound** anywhere: every prompt and notification is visual.

## 10. Explorer / shell integration

- Register under **HKCU** (no admin) via `RegSetKeyValueW`:
```
HKCU\Software\Classes\*\shell\SuperCopy\command        -> "SuperCopy.exe --sources %1 %2 ..."
HKCU\Software\Classes\*\shell\SuperMove\command        -> "SuperCopy.exe --move --sources %1 %2 ..."
HKCU\Software\Classes\Directory\shell\SuperCopy\command  -> ... "%1"
HKCU\Software\Classes\Directory\Background\shell\SuperCopy\command
HKCU\Software\Classes\Drive\shell\SuperCopy\command
```
- The app parses `--sources` (and `--move`), pre-loads the list, and prompts for the destination.
- Also create a **SendTo** shortcut (`%APPDATA%\Microsoft\Windows\SendTo\SuperCopy.lnk`).
- Install/uninstall toggles live in Settings. Note: on Windows 11 these entries appear under
  "Show more options" (classic menu).

## 11. Tray and lifecycle

- `Shell_NotifyIconW` with a `CreatePopupMenu`/TrackPopupMenu menu: **Open**, **Pause/Resume All**,
  **Cancel All**, **Exit**. Tooltip shows the active job and aggregate progress.
- Options: minimize-to-tray, close-to-tray.
- **Close-while-running guard:** on `WM_CLOSE`, if any job is active show a dialog:
  **[Minimize to tray] [Cancel & exit] [Abort & exit]**. Never silently lose in-flight work.

## 12. Settings

Persisted to `%APPDATA%\SuperCopy\settings.json` (shared format, read/write via `nlohmann/json`).
Sections of the settings dialog:

- **General:** workers, buffer size, small-file threshold, default overwrite policy, verify on/off +
  algorithm (CRC32 / SHA-1).
- **Behavior:** minimize-to-tray, close-to-tray, notifications, **sound = OFF by default**.
- **Transfer:** retry count + backoff, network timeout, small-file threshold.
- **Shell integration:** install/remove context menu, install/remove SendTo.
- **Update:** feed URL (GitHub Releases `latest`), check-on-startup, auto-check interval,
  download-only vs auto-install.
- **Advanced:** log path + verbosity, preserve flags (attributes/timestamps/ACL/owner).

## 13. Update checker and downloader

- **Check:** HTTPS `GET` of the GitHub Releases `latest` API via **WinHTTP** (5 s timeout) →
  parse SemVer + per-build asset URL. If newer than the running version, show a visual notice.
- **Download:** fetch the asset, then verify **SHA-256** (via bcrypt CNG) against
  `checksums.txt` published in the same release. Save to `%TEMP%`.
- **Apply:** the running exe is locked, so on exit spawn a tiny helper (or two-phase rename) that
  replaces `SuperCopy.exe` and restarts. Alternatively launch a separate installer.
- **Offline-safe:** timeouts, silent skip on failure, never blocks startup or a running copy job.
- Per-build assets are versioned in Releases; the legacy exe and any future arm64 build are separate
  assets, distinguished by name.

## 14. UI design and Direct2D rendering

The shipped UI is the FastCopy-derived information architecture expressed in the project's Win11
Fluent-like token system. It is implemented by src/ui/Theme.h, Renderer.*, MainWindow.*,
SettingsDialog.* and TrayIcon.*; the copy engine is not involved.

- **Window shell.** Native Win32 top-level window with a standard HMENU:
  File (Add Files, Add Folder, Remove, Clear, Exit), Tools (Settings, Install/Remove Explorer menu),
  Help (Check for Updates, About). Command IDs are 40001-40005, 40101-40103 and 40201-40202.
  About is an icon-less MessageBoxW whose version comes from Updater::GetCurrentVersion() (no
  RT_VERSION resource is embedded).
- **Command row.** Add Files and Add Folder are secondary buttons; Remove and Clear are tertiary;
  the right edge carries the selection summary. The regular row is 44 DIP high; controls are 32 DIP.
- **Source / destination form.** A read-only two-line Source summary (drop target) and a native
  destination EDIT with cue banner, Browse button and the same effective DPI as the renderer.
  Destination validity drives the danger frame, the focused-invalid ring and Copy/Move enablement
  (non-empty, !m_destinationInvalid, empty m_destinationError).
- **File list.** 32-DIP virtualized rows with Name, Size, State and Progress columns; hover,
  selection, focused-row ring and a 3-DIP semantic state bar. 12-DIP code-drawn vector file/folder
  glyphs are the approved exception to the former no-icon wording: no image or glyph-font asset,
  2-DIP stroke, token colors, no row/column shift. Per-row progress is the existing coarse entry
  aggregate, not per-file byte progress. The empty state is centered with title, body and Add
  Files/Add Folder actions.
- **Options rail.** Transfer mode (Copy/Move segmented), overwrite policy (Overwrite/Skip/Rename),
  Verify / Timestamps / Attributes / ACL checkboxes and the workers stepper. The rail scrolls when
  its viewport is shorter than its content.
- **Status strip.** Progress track and tabular percent, 14/600 state line and 12/400 detail line.
  Idle/completed/failed shows Copy + Move; running/paused shows Pause or Resume + Cancel. No separate
  progress window and no activity log pane.
- **Tokens.** Theme.h defines the semantic palette (32 color tokens; light is shipped, dark values
  are reserved), type roles 20/16/14/12/11 DIP at weights 400/600 with tabular numerals for numbers,
  spacing 4/8/12/16/24/32, radii 4/6/8, strokes 1/2/3 DIP, hard elevation offsets 2/4 DIP and motion
  90/150/200 ms honoring SPI_GETCLIENTAREAANIMATION. High contrast maps tokens to GetSysColor.
- **States and interaction.** Rest, hover, pressed, disabled, focused and selected are explicit.
  Focus is a 2-DIP outer + 1-DIP inner ring; the Destination field also shows a centered 2-DIP
  danger or accent border, so focused-invalid remains distinct. Interactive color states snap in v1;
  only the progress fill eases (150 ms) and reduced motion snaps it. The other motion tokens are
  reserved for Phase-2 polish. The main window has an 18-stop Tab order, Space/Enter activation,
  arrow/Home/End/Page navigation, Ctrl+O, Ctrl+Shift+O, Ctrl+, and Delete; Esc closes menus/dialogs and never cancels a running copy. Native tooltips
  reveal ellipsized list names, the command-row summary and the status detail. No sound is used.
- **Layout and DPI.** The design grid is 1120x760 DIP default, 880x620 DIP minimum, compact 720x450
  and tight 640x360. One effective DPI feeds the layout, renderer and native EDIT; Px = lround(DIP *
  dpi / 96). WM_GETMINMAXINFO enforces the minimum with AdjustWindowRectEx, WM_DPICHANGED re-applies
  the one DPI, and a work-area-aware minimum/reflow keeps destination, actions and status on-surface
  at 100/125/150/200% and smaller work areas.
- **Settings.** Native resizable dialog: 760x560 DIP default, 640x420 DIP minimum, scrollable page,
  pinned 32-DIP footer with Restore defaults / Save / Cancel. Page and footer chrome are
  token-painted (surface, 1-DIP border, radius 8); the controls remain native for IME, accessibility
  and OS theming, which is the documented deliberate hybrid. There is no Apply button.
- **Rendering rules.** Use Direct2D 1.0 + DirectWrite for all primary surfaces; native child controls
  only where they are required for text/IME/accessibility (destination EDIT and Settings dialog). Do
  not add D2D 1.1 effects, WebView/Chromium, new fonts, new images, new DLLs or heavy animations; the
  GPU idles near 0% and stays low during transfers. Offscreen D2D harness renders are the visual
  verification method; live PMv2 captures are used for the native Settings surface.

## 15. Network / cloud paths (SMB / NFS / online drive)

- Treat them as ordinary paths: UNC (`\\server\share`), mapped drives, OneDrive/Dropbox
  placeholders all go through `ReadFile`/`WriteFile`.
- Detect reparse points / placeholder files (cloud placeholders); on read, they hydrate normally.
- Retry-with-backoff for transient `ERROR_NETWORK_*` errors; avoid `FILE_FLAG_DELETE_ON_CLOSE`.
- Surface throughput honestly; keep the UI responsive on slow links (throttled progress already does).

## 16. Error handling and edge cases

- Per-file try/catch (Win32 `GetLastError`) → classify (access denied, file-in-use, network timeout,
  path-too-long, source missing) → retry per policy → mark Failed/Skipped with reason; the **job
  continues** (no all-or-nothing).
- Normalize long paths with the `\\?\` prefix.
- Guard against destination-inside-source and self-copy.
- Pre-check free space on the destination volume.
- Clean up partial files on cancel/failure.
- Write a full run log; show an on-screen error summary at the end.

## 17. Project structure

```
supercopy/
  CMakeLists.txt
  .github/workflows/ci.yml
  build.ps1
  src/core/   CopyEngine.cpp/.h, JobItem.h, JobQueue.cpp/.h, Worker.cpp/.h,
              ConflictResolver.cpp/.h, MetadataHandler.cpp/.h, Settings.cpp/.h,
              ShellRegistration.cpp/.h, Updater.cpp/.h, Verify.cpp/.h,
              ProgressEvent.h, PathUtils.cpp/.h
  src/ui/     MainWindow.cpp/.h, Renderer.cpp/.h, TrayIcon.cpp/.h,
              SettingsDialog.cpp/.h, ConflictDialog.cpp/.h
  src/main.cpp
  src/resource.rc, src/app.manifest
  tests/      Catch2 unit tests
  README.md  AGENTS.md  DESIGN.md
```

## 18. Implementation phases

1. **Skeleton:** CMakeLists (static CRT, x64, `_WIN32_WINNT=0x0601`), `src/main.cpp` stub window,
   CI that builds it. Then single-file streaming copy with progress/pause/cancel.
2. **Parallel engine:** worker pool + queue; move semantics (same-volume rename, cross-volume copy+delete).
3. **Metadata/ACL** restore; conflict policies + dialog.
4. **Settings** (JSON) + settings dialog (Direct2D).
5. **Tray** + lifecycle guard; notifications (no sound).
6. **Shell/SendTo** registration + install/uninstall.
7. **Verify, retry, long-path, network polish; logging.**
8. **Updater** (WinHTTP check/download + SHA-256 verify + self-replace).
9. **Release wiring:** GitHub Release + checksums feed the updater.
10. **Tests + acceptance pass;** publish and verify on a clean offline PC (Win7/8 VM + Win11).

## 19. Testing

- **Unit (Catch2, `tests/`):** conflict resolver, path normalization, metadata handler, settings
  round-trip, queue cancel/pause semantics, updater version-compare + hash-verify (fake HTTP).
- **Manual:** same-volume move (rename), cross-volume copy, ACL inheritance, cancel mid-large-file,
  SMB copy, close-while-running dialog, context-menu install/uninstall, update check/download online
  and offline, **launch the exe on a clean PC with no runtime and no internet**.

## 20. Acceptance criteria (the finished app)

- One ~2–10 MB exe runs on a clean offline PC with nothing installed (verified Win7 SP1 → Win11).
- UI is Direct2D (GPU) rendered, idle GPU ~0%, responsive during a multi-GB copy.
- Speed + ETA shown; pause/resume/cancel work mid-transfer.
- Same-volume move is instant; copies inherit destination ACL and preserve attributes/timestamps.
- Context menu + SendTo work; tray + close-while-running warning present; no sound.
- Updater downloads, verifies, and applies updates (and degrades gracefully offline).
- GitHub Actions builds, tests, and publishes a Release with checksums.

## 21. Coding conventions

- C++17; `std::wstring`/`wchar_t` for all paths and UI text (Win32 wide APIs).
- RAII for all HANDLEs/COM (`wil::unique_handle` pattern or a small local wrapper); no manual leaks.
- Core must not include `<windows.h>` UI headers beyond the minimal data types; keep it testable.
- All cross-thread progress via `PostMessage`; never touch UI from a worker thread.
- Prefer `std::atomic<bool>` for cancel, `HANDLE` events for pause.
- Log to `%APPDATA%\SuperCopy\supercopy.log` with verbosity from settings.
