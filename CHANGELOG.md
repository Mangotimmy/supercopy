# SuperCopy Changelog

All notable changes to SuperCopy are documented in this file.

## [v1.0.39] - 2026-12-30

### Added
- **Windows Startup & System Tray Launch**: Added per-user `HKCU\...\Run` startup toggle (`Launch SuperCopy automatically when Windows starts`) and `Start minimized in notification area` (`--tray`) across both the Fluent Direct2D Settings view, the Win32 Settings dialog, `SuperCopySetup.exe`, and Inno Setup, with automatic Run-entry cleanup on uninstall.
- **Everyday Daily-Use Essentials**: Added `Open destination folder on finish`, `Auto-clear completed items`, `Confirm before exiting during active transfer`, `Single-click tray icon toggle`, `Remember last active workspace tab`, a system-wide `RegisterHotKey` Global Summon Hotkey (`Ctrl+Alt+S`), one-click Transfers empty-state Clipboard Quick-Paste pill + global `Ctrl+V`, and 1-click JSON Settings Export / Import / Reset.
- **Interactive Special Day Centerpiece Animations (All 6 Holidays)**: Clicking the empty-state holiday mascot (Christmas Snowman, CNY, Easter, Sakura, Mid-Autumn, Halloween) triggers a 4-phase interruptible physics animation: directional strike squish + shockwave ring → morph into a bespoke Nano Banana 3D rolling orb (Snowball, Lantern Orb, Painted Easter Egg, Sakura Sphere, Mooncake Wheel, Rolling Pumpkin) with particle trail → soft edge rebound & return roll → spring pop-back into the mascot (with gentle in-place pulse under `reduced_motion`).
- **Website v1.0.39 Refresh**: Updated `website/` with Nano Banana 3D hero, P2P, and seasonal showcase artwork, zh-Hant / English language switcher, multi-platform Windows/macOS/Linux GitHub Releases downloads, native CSS Scroll-Driven Animations with IntersectionObserver fallback, smooth `<details>` height interpolation, and Cross-Document View Transitions.

### Fixed
- **Compact Mini-Mode "Expand Main Window" Button**: Fixed invisible full-window caption buttons (`caption_close` / `caption_maximize`) shadowing the top-right Mini-Mode expand button (`展開主視窗`), blocked Settings-tab click interception and ghost child `EDIT` controls while in Mini-Mode, widened the expand button dynamically across all 6 languages, made the full Mini-Mode pill draggable with double-click-to-expand, and preserved maximized window state on restore.

## [v1.0.38] - 2026-12-27

### Added
- **TCP + UDP Hybrid Parallel Streaming (Up to 128 Connections)**: Added simultaneous `TCP + UDP Hybrid` transport mode with dynamic work-stealing across up to 128 parallel connections for LAN P2P and WAN Share Code V3 striped transfers, automatic TCP fallback if UDP is blocked, and a 64 MiB aggregate kernel socket buffer budget to prevent `WSAENOBUFS`.
- **Seasonal Themes, Decorations & Easter Egg Mode**: Added 6 seasonal themes (CNY, Easter, Sakura, Mid-Autumn, Halloween, Christmas) with Nano Banana 3D sprites/backdrops packed into `seasonal_decor.scpak`, festive title-bar hats, and 5-click title-logo Easter egg unlock.
- **Touch & Pen Scrolling in Settings**: Added native `WM_POINTER*` (Win8+) and `WM_GESTURE` (Win7) touch panning with inertial coasting across Settings and main workspaces.
- **Crash Guard & Windows Diagnostics Troubleshooter**: Added crash log capture, hang diagnostics, and a built-in Windows diagnostics troubleshooter.
- **Mount Path Autocorrect & Suggestions**: Added smart mount path normalization, autocomplete suggestions, and structured remote protocol error diagnostics (SMB/UNC, FTP/FTPS, SFTP, WebDAV, NFS).

### Fixed
- **Settings Touch Dropdown & Popover Dismissal**: Tapping outside an open dropdown or color picker in Settings now dismisses it immediately without accidentally toggling underlying controls, and swiping outside closes and scrolls smoothly.
- **Quick Theme Popover Click-Through**: Blocked clicks, hover leaks, and wheel events from reaching underlying controls while the Quick Theme Popover is open.
- **Windows Login Auth & Empty Credential Handling**: Fixed SMB/UNC credential validation for empty or wrong passwords and ensured remote protocol exceptions surface cleanly to the UI.
- **32-bit (x86) & Compiler Cleanliness**: Fixed `RawSocket` width mismatch on `i686-pc-windows-msvc` and eliminated all `fetch_update` deprecated, strict-provenance, and `LNK4104` warnings across the workspace.

## [v1.0.33]

### Added
- SuperCopy project site with GitHub Releases downloads and a link to the update history.
- The Windows x64 installers bundle the Explorer right-drag extension. The Explorer integration option adds **Copy here with SuperCopy**.
- Send files and folders from a mounted remote site to a connected duplex peer. The sender stages the selection locally before transmitting it.
- Download a shared selection as ZIP or 7-Zip from the phone browser. Duplex transfers can optionally ZIP folders before sending or extract archives after reception.

### Improved
- Duplex small-file transfers can keep up to four packed batches in flight while waiting for receiver acknowledgements.
- The transfer view separates completed items from active files and keeps receive actions below the list. Peer refresh animates for ten seconds and starts discovery immediately.
- Dual-pane remote-to-remote transfers retain the selected file type and size, including files without extensions.
- Per-transfer logs flush before the engine reports completion.
- SHA-256 verification and duplicate scanning are configurable, with separate preparation and transfer progress.

## [v1.0.30] - 2026-12-14

### Added
- Queue new transfer batches while a transfer is already running (drag-and-drop, browser pane copy/move, or composer Start now enqueue cleanly into Pending Batches).
- Deep remote directory browser modal (`Browse Remote Folder`) for Job Manager & Windows Task Scheduler (FTP, FTPS, SFTP, WebDAV, NFS, and UNC).
- Internet URL (`http://` / `https://`) support for custom Background Images with non-blocking WinHTTP download and local caching.
- Minimized tray balloon notifications (`balloon_notify_finish_minimized`) fully wired and unlocked in Settings.
- Structured versioned release notes in the What's New dialog backed by `CHANGELOG.md`.

### Fixed
- **100,000+ Small-File Performance & Hidden Code Storms**:
  - Buffered `TransferLog`, `UndoLog`, and `ResumeJournal` with 64 KiB `BufWriter` and amortized flushes (eliminating O(N×1000) full-file rewrite storms).
  - Batch queue popping (`pop_batch(32)`), lock-free `QueueGate` fast path, SMB brand-new small-file direct create, removal of redundant EOF `ReadFile` syscalls, and throttled UI/P2P `PostMessageW` updates.
  - Eliminated O(N log N) `String` allocation storm in file browser sorting (`sort_by_cached_key`) and upgraded `ShellIconCache` to true LRU eviction.
  - Stopped unnecessary 60 Hz idle repaints on the LAN Transfer tab when no P2P session is active.
- **Diff Mode Remaining Data Size**: Skipped files in Diff/Exist/Sync modes now subtract their bytes from effective total/remaining data size so ETA and remaining bytes stay accurate.
- **Smooth Slider Dragging**: Settings sliders now capture mouse input, track smoothly without per-pixel disk saves, and flush settings once on mouse release.
- **P2P Full-Duplex & Network Reliability**:
  - Fixed 600 ms mid-frame TCP timeout desync in `duplex_session` via `peek` before raising read timeout.
  - Fixed legacy V3 fallback double-`HELLO` / duplicate `SenderPeerConnected` and multi-peer LAN duplex channel isolation.
  - Added error ACK on `OP_SMALL_BATCH`, corrupt `.scpart` cleanup on `OP_FILE_END`, read-only attribute clearing before overwrite, and 32-client concurrency cap on Phone Web Remote.
- **UI, Localization & Installer Polish**:
  - Fixed SMB Share Picker subtitle clipping (`FluentFieldKind::List` auto-expands for wrapped labels).
  - Translated remaining hardcoded English status messages in Job Manager, Site Manager, Filter dialog, and refreshed LAN Firewall status when switching languages.
  - Deduplicated `.lnk` Desktop & Start Menu shortcuts across Per-User, OneDrive Known Folder Move, and All-Users folders on install/upgrade.
  - Guarded native Win32 child `EDIT` controls from bleeding through Direct2D modals, auto-declined dismissed incoming LAN offers, and added dry-run confirmation for GUI Undo.

## [v1.0.29] - 2026-12-10

### Added
- True single-stream Full-Duplex P2P architecture over LAN and WAN Share Code (simultaneous bidirectional file transfer + clipboard sync).
- Dual-pane file browser with drag-and-drop transfers, inline path/filter edits, and mount sidebar.

### Fixed
- Fixed P2P transfer completion crash and improved WAN tunnel fallback (Cloudflare Quick Tunnel + Bore relay).
- Improved Fluent UI theming across Quick Mount, Settings, and LAN Transfer views.

## [v1.0.28] - 2026-12-07

### Added
- Native Windows 11 Fluent Settings view with custom UI font family, size scaling, and live Liquid Glass strength.
- Multi-architecture CI builds (`x64`, `x86`, `arm64`) and Inno Setup 6 installer packaging.

### Fixed
- Fixed 32-bit (`i686`) Win32 `SetWindowLongPtrW` and packed struct alignment build errors.
- Fixed LAN device discovery and terminal console close button behavior.
