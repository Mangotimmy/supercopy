# SuperCopy

[Project website and downloads](https://mangotimmy.github.io/supercopy/) · [Changelog](CHANGELOG.md)

A lite, fast, GPU-rendered Windows **file copy & move** tool (FastCopy / RoboCopy inspired).

- **Small:** one ~2–10 MB exe (well under 30 MB).
- **No runtime:** static CRT, nothing to install, works **offline** on a clean PC.
- **Wide OS support:** Windows 7 SP1 → Windows 11 from a single build.
- **GPU rendering:** Direct2D + DirectWrite (idle GPU ~0%).
- **High-I/O copy:** bounded parallel workers, chunked streaming, live speed + ETA,
  pause/resume/cancel, verify, retry.
- **Remote storage:** FTP/FTPS, WebDAV/WebDAVS, SFTP (SSH2) and native NFSv3, plus local staging
  for remote-to-remote copies. SFTP/WebDAV are Pro features; FTP/FTPS and NFSv3 are free.
- **Explorer integration:** context-menu entries + SendTo shortcut.
- **Tray + safe close:** system tray with progress; warns before closing while jobs run.
- **Auto-update:** checks GitHub Releases, downloads, SHA-256-verifies, self-replaces.
- **No sound** prompts/notifications.
- **allow support crate** if function is difficult build can use .

## Requirements to build (developer machine only)

The shipping implementation is **Rust** (`Cargo.toml`), built with the MSVC toolchain.

- Windows 10/11, the **Rust toolchain** (stable, `x86_64-pc-windows-msvc`) and the MSVC linker
  from **Visual Studio 2022 Build Tools** (C++ build tools workload). PowerShell 7 for the
  packaging script.
- `DESIGN.md` and `CMakeLists.txt` describe the original C++ design; they are kept for reference.
  They are **not** the build of the shipping app.

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
rustup default stable-x86_64-pc-windows-msvc
```

## Build

The canonical build is `build.ps1` (cargo build + tests + `dist\` packaging + checksums):

```powershell
.\build.ps1              # build, test, package dist\SuperCopy.exe and checksums
.\build.ps1 -SkipTests   # build + package only (used by the release/verification flow)
```

Manual cargo equivalents (do not add binaries for a syntax check; use `cargo check`):

```powershell
cargo check --all-targets
cargo build --release
cargo test --release
cargo test --release --all-targets
```

Output: `target\release\SuperCopy.exe` (and `dist\SuperCopy.exe` after packaging).

Clean build output and caches (`cargo clean`, then removes `target\` and `dist\`):

```powershell
.\clean.ps1             # clean everything
.\clean.ps1 -WhatIf     # dry run: show what would be removed
.\clean.ps1 -KeepDist   # keep dist\SuperCopy.exe + checksums
```

## Deploy (other PC, no internet)

Copy `SuperCopy.exe` to the target PC and run it. Nothing else is needed.

- **Windows 7:** requires SP1 + Platform Update **KB2670838** (for Direct2D); otherwise Win8+ works
  as-is. Win7 is EOL and supported best-effort.
- **Unsigned exe:** SmartScreen may show "Windows protected your PC" — click
  **More info → Run anyway**.

## Settings

Stored in `%APPDATA%\SuperCopy\settings.json` (edit from the in-app Settings dialog). The field
inventory, including the four controls that are intentionally disabled with a translated reason,
lives in `docs/settings-inert-inventory.md`.

## Remote-to-remote transfers

FTP/FTPS, WebDAV/WebDAVS, SFTP and NFSv3 copies to another remote endpoint use a unique local
staging file (download the source, upload the staged file), so no remote URL is ever passed to the
local file APIs.

- Staging directory: `%TEMP%\SuperCopy`.
- Documented fallbacks when that location is not writable (some managed hosts restrict `%TEMP%`
  for spawned binaries): `%LOCALAPPDATA%\SuperCopy\temp`, then `%APPDATA%\SuperCopy\temp`, then
  `SuperCopy-relay-temp` next to the executable.
- The staging file is removed on success, failure, cancel and pause-then-cancel. A Move deletes
  the remote source only after the upload and verification succeeded.
- Single-line remote downloads stage to a sibling `*.supercopy_tmp_*` file and commit atomically;
  stale staging files are age-gated and reaped before a new run.

## Docs

- `docs/function.md` — current feature specification and known limitations (authoritative).
- `docs/settings-inert-inventory.md` — settings/CLI field inventory (zero unexplained rows).
- `docs/manual/` — end-user manual (HTML sources + generated PDFs).
- `AGENTS.md` — how to build/extend this project.
- `DESIGN.md` — original C++ design document, kept for reference.
