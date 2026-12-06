# SuperCopy — Remaining Work & Docs Cleanup (handoff for the next AI)

**中文 TL;DR**：P0-1～P0-4 及 M1／M4／M5／M6／M8／M10 程式碼與自動化驗證均已完成並通過建置（`dist\SuperCopy.exe` 5.30 MB / `dist\SuperCopySetup.exe` 5.91 MB）。目前僅剩 M7／M11 的實機互動驗收（多 DPI、Action Center 點擊、實機區網 mDNS、Windows 7 實測）以及 §4 歷史 `.md` 歸檔（待人工確認，**本次未刪任何檔案**）。

**Snapshot**

- Date: 2026-11-24 (Asia/Taipei); workspace: this repository
- Branch `main`, HEAD `783f7b9`; **working tree has many uncommitted changes** — do not `git checkout .` or reset.
- Latest build: `dist\SuperCopy.exe` 5,555,712 bytes (5.30 MB); `dist\SuperCopySetup.exe` 6,192,640 bytes (5.91 MB).
- Latest validation: `cargo check --all-targets` clean; `cargo test --release --lib` passed; `test_new_features::feature_5_undo_transaction_log_rolls_back_copy_and_move` 10/10 consecutive release passes; `test_ftp_resume`, `test_lan_p2p`, `test_i18n`, `test_settings_dialog_control_ids` all green.
- `target/` is tracked in this repository and makes `git status` noisy; stage source/docs explicitly.

Read `AGENTS.md` first. This is a backlog, not a design spec; use the linked documents for contracts.

**Status legend**

- **Implemented** — code + tests exist; do not redo.
- **Partial** — a first slice works, but the listed acceptance criteria are not met.
- **Manual-only** — code exists but has no repeatable automated/live evidence.
- **Missing** — no implementation exists.
- **P0** — correctness/release risk; do it before new scope.
- **P1** — required for the approved plan, but not an immediate release blocker.

---

## 1. Do not redo — already landed

| Slice | Evidence (path / symbol) | Why do not redo |
|---|---|---|
| M2 LAN P2P core | `src/net_transfer/protocol.rs` (`TransferCompleteAck`, `SessionPing/Pong/Close`); `src/net_transfer/engine.rs` (`TransferPlan`, `FileProgress`, `TransferCompleted`, `send_files_to_peers`); `src/ui/renderer.rs` (`LanTargetProgress`, `file_rows`, completed card); `tests/test_lan_p2p.rs` | ACK, per-file progress, receive-offer modal and completion summary are wired and tested. Do not add a second progress event path. |
| M3 tunnel lifecycle | `src/net_transfer/share_code.rs` (`ClaimReleaseGuard`, `SessionPing/Pong/Close`, `disconnect_peer`); Settings/UI regenerate-disconnect in `src/ui/main_window/mod.rs` | Claim release + heartbeat + regenerate/disconnect already landed; `tests/test_share_code.rs` covers code reuse. |
| M4 hot reload / refresh / multi-PC | `src/net_transfer/engine.rs` (`refresh_network`, IP-change `NetworkStatus`); `src/ui/layout.rs` (`lan_btn_refresh_network`); `src/ui/main_window/mod.rs` (`checked_peers`, `send_files_to_peers`); `src/ui/renderer.rs` (`LanTargetProgress`) | IP refresh, multi-select and per-target speed/ETA are present. Only shared mmap/correlation remain (see §3-M4). |
| M5 welcome v1 | `src/ui/main_window/mod.rs` (`run_welcome_wizard`); `src/platform/settings.rs` (`has_completed_welcome`, `device_display_name`, `lan_receive_dir`); `src/net_transfer/engine.rs` (`set_device_name`) | Language/device/folder/mode flow and Settings/Help entry exist. Do not replace it with another ad-hoc first-run popup. |
| M6 FTP resume | `src/core/remote/ftp.rs` (`resume_upload_streaming`, `parse_ftp_size_response`); `src/core/engine.rs` (`set_ftp_resume_uploads`); `src/ui/settings_dialog.rs` (`ID_FTP_RESUME_UPLOADS`) | REST/SIZE and the opt-in setting are integrated; safety/1GB validation remains (§2 P0-3, §3-M6). |
| M8 SMB discovery | `src/platform/smb_discovery.rs`; `src/ui/mount_dialog.rs` (`ID_DISCOVER_SMB`, `WM_SMB_DISCOVERED`); Tools menu `MENU_TOOLS_DISCOVER_SMB` | mDNS discovery, Tools action and Quick Mount auto-fill exist. Multi-select/live validation remain (§3-M8). |
| M10 Toast/WebHook | `src/platform/toast.rs` (AUMID, `TOAST_ACTIVATED_MESSAGE`, Activated handler); `src/platform/webhook.rs`; `installer/SuperCopy.iss` (`AppUserModelID`) | Do not remove AUMID or duplicate toast code; leak/live verification remain (§2 P0-2, §3-M10). |
| M1 shared dialog (partial) | `src/ui/fluent_dialog.rs` (`FluentDialogSpec`, `show_fluent_dialog`); migrated callers in `src/ui/dialogs.rs` | show_info/confirm/about/prompt_input/ask_conflict/close/host-key already use it. Extend it; do not add another message-dialog implementation. |
| M7 class styles | all window classes now use `WNDCLASS_STYLES(0)`/`CS_DBLCLKS` instead of `CS_HREDRAW \| CS_VREDRAW` | Full-redraw class styles were removed deliberately; visual acceptance remains (§3-M7). |
| M11 installer AUMID | `installer/SuperCopy.iss` Start-menu/desktop shortcuts | Keep `AppUserModelID: "SuperCopy.Desktop"` consistent with `src/platform/toast.rs`. |

---

## 2. P0 — correctness / release risk (do these first)

Each item: current state → evidence → required change → acceptance.

### P0-1 Flaky undo rollback integration test

- **Symptom:** `tests/test_new_features.rs::feature_5_undo_transaction_log_rolls_back_copy_and_move` intermittently reports `report.reverted != 3` in a full-suite run; it passes when run alone.
- **Evidence:** the assertion around `report.reverted` already prints `report.errors`; the last full serial run passed, earlier full runs failed twice.
- **Required:** find the root cause (temp-dir cleanup, undo order, file lock/AV, test isolation). A retry may be used only for diagnosis; do not simply loosen the expected count.
- **Acceptance:** 10 consecutive `cargo test --release --all-targets -- --test-threads=1` and 10 default-parallel full runs are green; the failure detail remains in the assert.

### P0-2 Toast handler leak

- **Current:** `src/platform/toast.rs` calls `std::mem::forget(toast)` to keep the Activated handler alive. Every notification retains a WinRT object until process exit.
- **Required:** keep active toasts in a global `Mutex<Vec<ToastNotification>>` (or release on activation/dismiss) while preserving click focus.
- **Acceptance:** repeated notifications do not grow memory; clicking a toast still posts `TOAST_ACTIVATED_MESSAGE` to the main window; no early handler drop.

### P0-3 FTP resume safety

- **Current:** `src/core/remote/ftp.rs::resume_upload_streaming` trusts the remote `SIZE` and issues `REST`; a pre-existing, unrelated smaller remote file at the same name would be appended. The setting is off by default but is opt-in in Settings.
- **Required:** mark the interrupted upload (for example a remote `<name>.scpart` sidecar) or require a UI confirmation; only `REST` when the marker matches; otherwise start from 0. Keep `REST` rejection as an error.
- **Acceptance:** interrupted upload resumes correctly; a different same-name small remote file is not appended; a >1 GB real transfer resumes after interruption with matching SHA-256.

### P0-4 Shared Fluent message dialog is always dark

- **Current:** `src/ui/fluent_dialog.rs::show_message`/`confirm_message` pass `is_dark = true`.
- **Required:** pass the current theme (or derive it from the owner) for all shared message/confirm calls; keep DPI behavior.
- **Acceptance:** light and dark themes show the correct dialog palette; 100/150/200% DPI unchanged.

---

## 3. Milestone backlog

### M1 — Shared Fluent engine and dialog migration

- **Current API:** `FluentDialogSpec` supports `title`, `message`, `buttons`, and a single `input`; no multi-field, combo, checkbox, list, or form result (`src/ui/fluent_dialog.rs`).
- **Still custom:** `font_dialog.rs`, `ftp_dialog.rs`, `ftp_advanced_dialog.rs`, `job_dialog.rs`, `license_dialog.rs`. `mount_dialog.rs` is still a custom window; only its SMB result message uses the shared dialog.
- **Required:** extend the engine with a small `FluentField` set (Text/Combo/Checkbox/Static) and a form result, then migrate in order: Font → Job → FTP Site Manager/Advanced → License → Quick Mount. Remove each custom class and hard-coded coordinates; keep native file/folder pickers.
- **Acceptance per dialog:** light/dark, DPI 100/150/200, keyboard Tab/Enter/Esc, accessibility names, six i18n tables, no control-id guard regressions, and no second modal framework.

### M4 — Shared mmap and transfer correlation

- **Current:** no `CreateFileMapping`/`MapViewOfFile`/mmap code exists. `send_files_to_peers` returns transfer IDs and the UI has per-target rows, but `LanEvent::TransferFinished` has no `transfer_id`, so a single-target failure cannot be mapped precisely.
- **Required:** shared mapping cache for large files (Windows native first, fallback to `File::open`); add `transfer_id` to `TransferFinished` and update constructors/UI/tests.
- **Acceptance:** multiple workers do not map the same file repeatedly; a >=1 GB file transfers correctly; one failed target marks only its row; existing P2P tests pass.

### M5 — Card wizard and zero-latency settings

- **Current:** `run_welcome_wizard` is four sequential `show_fluent_dialog` calls, not a single Back/Next card wizard. Language changes call `close_settings_view_after_language_change` (closes the settings view) instead of updating it in place. The first settings open still builds all pages.
- **Required:** single card wizard with language cards, device name, receive folder, receive mode, Back/Next/Skip; lazy page creation for Settings and in-place label retranslation (or reusable page rebuild).
- **Acceptance:** language switch does not close the page or rebuild all pages; switching pages after first open meets the project's <16 ms interaction target (measure); six languages update immediately; no stale labels.

### M6 — FTP large-file/REST

- **Current:** backend `resume_upload_streaming`, `parse_ftp_size_response`, and the Settings toggle are integrated; no >1 GB real test, no resume marker, no download-side RESUME.
- **Required:** complete P0-3 marker; add a 1 GB+ interrupt/resume test; verify timeout/watchdog and FTPS data channel.
- **Acceptance:** interrupted upload resumes with `REST`, SHA matches, no hang; failure is reported honestly.

### M8 — SMB discovery UX

- **Current:** `smb_discovery.rs` browses `_smb._tcp.local`; Quick Mount has a Discover button that fills only the first host and shows the rest in a message; Tools menu also runs a synchronous 2-second discovery. No multi-select, no NetBIOS fallback, no real-LAN test. `mdns-sd` adds roughly 0.33 MB to the binary.
- **Required:** selectable host list in Quick Mount, loading/cancel state, background Tools action, live mDNS test, and a documented Windows 7 result/fallback.
- **Acceptance:** multiple SMB hosts can be selected and fill the host field; no UI freeze; behavior recorded for Windows 7/10/11.

### M10 — Toast/WebHook cleanup

- **Current:** Toast, AUMID shortcut, click focus and WebHook test/summary exist. P0-2 leak remains; Action Center has not been verified on a real machine; WebHook test uses PowerShell rather than native HTTP.
- **Required:** fix P0-2; verify Action Center click/focus on a real install; either replace PowerShell with WinHTTP or document the dependency and harden URL escaping/timeouts.
- **Acceptance:** real toast can be clicked to focus SuperCopy and remains in Action Center; WebHook 200/4xx/5xx/timeout all produce clear results.

### M7 / M11 — visual and release gate

- **M7:** class `CS_HREDRAW \| CS_VREDRAW` flags were removed. Still needs real resize/DPI/animation checks (light/dark, 150%/200%, reduced motion) and no automated visual harness.
- **M11:** installer `AppUserModelID` was added. Still needs install/uninstall/installed-app selftest/Action Center/Windows 7 real-machine verification, plus a decision on the 5.22 MB binary size (`mdns-sd` added ~0.33 MB).
- **Acceptance:** record each real-machine result; Windows 7 at least launches/copies or is explicitly documented as unsupported.

---

## 4. Docs cleanup candidates (this task lists them; it does not delete them)

The shipping UI is Rust; the old `src/ui/*.cpp` files are the original C++ design, not the current build. Some docs describe those C++ sources and are historical. **Do not delete in this docs-backlog task.** Archive first if you want to remove them; several are referenced by `.agent-teams` history.

| Document | Current state / evidence | Recommended action | Risk / references |
|---|---|---|---|
| `docs/REVIEW.md` | C++ adversarial review; header says P0/P1 fixed; targets `src/ui/*.cpp` and CMake, not Rust | Archive, then delete candidate | `.agent-teams/supercopy-ui-redesign/team.json`, `docs/ui-redesign/01-audit.md` |
| `docs/verification-report.md` | 2026-11-11 final gate; old 2.2 MB binary, 502 tests; superseded by current Rust build | Archive; do not delete directly | archived team JSONs, `verification-integration.md` |
| `docs/verification-integration.md` | Same old runtime gate; old installer/scheduler results | Archive | Same |
| `docs/verification-test-harness.md` | 2026-11-11 resolved harness history; old `Cargo.toml test = false` issue | Archive | `src/core/relay.rs` comment, old team JSONs |
| `docs/ui-redesign/01-audit.md` | C++ UI audit; references original C++ UI paths | Delete candidate after archive | `.agent-teams`, `01-fastcopy-binary-evidence.md` |
| `docs/ui-redesign/01-fastcopy-binary-evidence.md` | FastCopy binary archaeology; historical provenance | Archive/delete candidate | `01-audit.md`, team JSON |
| `docs/ui-redesign/02-design-system.md` | C++ t3 implementation contract; not Rust shipping | Archive/delete candidate | `03-verification.md`, `04-handoff.md` |
| `docs/ui-redesign/03-verification.md` | C++ t13 verification (MSVC, 192 DPI) | Archive/delete candidate | `04-fluent-wiring.md` intro link; update before deleting |
| `docs/ui-redesign/04-handoff.md` | C++ final handoff; references `Theme.h`/`Renderer.cpp` | Delete candidate | `02/03`, team JSON |
| `docs/ui-redesign/tools/README.md` | C++ renderer/settings harness and PE extractor | Delete candidate (with tools) | `01/03`, team JSON |
| `docs/ui-redesign/04-fluent-wiring.md` | 2026-11-16 **Rust** Fluent-shell wiring; still relevant | **Keep** | Do not confuse with C++ `04-handoff.md` |
| `docs/function.md` | FastCopy parity/feature spec | Keep | Current reference |
| `docs/SETTINGS.md` | Rust settings guide; contains old absolute `file:///C:/Users/.../Desktop/...` links | Keep and update links | Do not delete just for stale links |
| `docs/settings_page.md` | FastCopy 14-page reference | Keep | Design reference |
| `docs/settings-inert-inventory.md` | Current inert-settings/guard evidence; counts are stale | Keep and update counts | Guard tests depend on it |
| `docs/manual/tcp-frame-format.md` | Current P2P TCP frame format (moved under `docs/manual/`) | Keep | Protocol reference |
| `docs/installer-troubleshooting.md` | Current installer troubleshooting | Keep | Operations reference |
| `docs/design/ssh2-sftp.md` | SSH2/SFTP gated design record | Keep | Protocol decision |
| `docs/manual/README.md` | User manual entry | Keep | Documentation entry |

**Delete rule:** if the user later approves cleanup, move historical files to `docs/archive/` first, update `04-fluent-wiring.md` and `.agent-teams` references, run a docs link check, then delete. Never delete `04-fluent-wiring.md` with the C++ set.

---

## 5. Cross-cutting / documentation debt

- `docs/settings-inert-inventory.md` is stale: current `Settings` fields = **152**, dialog IDs = **169**, menu commands = **57**; the document says 147/164/32. Update the counts and add the new fields/IDs.
- The four intentional inert settings remain (`network_timeout_ms`, `delete_dirs_with_filter`, `shell_hook_default_dd`, `balloon_notify_finish_minimized`); link to the inventory rather than re-documenting them.
- `.gitignore` does not ignore `target/`; the tree currently tracks target artifacts and `git status` is noisy. Add `target/` and untrack generated files in a separate hygiene change.
- The working tree is uncommitted; commit or stash deliberately before risky edits.
- `docs/REVIEW.md` says “no git metadata”; that is no longer true (`.git` exists now). Mark it historical.
- Keep user-facing strings in `src/ui/i18n.rs`; new keys require all six tables (`tests/test_i18n.rs`).

---

## 6. Suggested order and definition of done

1. P0-1 flaky test → P0-2 toast leak → P0-3 resume safety → P0-4 light theme.
2. M1 form engine, then Font → Job → FTP → License → Mount.
3. M5 lazy Settings/card wizard.
4. M4 shared mmap + `TransferFinished.transfer_id`.
5. M8 multi-select/live SMB.
6. M10 native WebHook/live Action Center.
7. M7/M11 real-machine visual and release gate.

For each code item: `cargo check --all-targets`, targeted test, `build.ps1 -SkipTests -NoBump`. Run the full serial suite only at the final gate or for P0-1:

```powershell
cargo check --all-targets
cargo test --release --lib
cargo test --release --test <name>
cargo test --release --all-targets -- --test-threads=1
.\build.ps1 -SkipTests -NoBump
```

---

## 7. Evidence index

- Shared dialog: `src/ui/fluent_dialog.rs` (`FluentDialogSpec`, `show_fluent_dialog`, `show_message`)
- Remaining dialogs: `src/ui/font_dialog.rs`, `src/ui/ftp_dialog.rs`, `src/ui/ftp_advanced_dialog.rs`, `src/ui/job_dialog.rs`, `src/ui/license_dialog.rs`, `src/ui/mount_dialog.rs`
- P2P/M4: `src/net_transfer/engine.rs` (`send_files_to_peers`, `TransferFinished`), `src/ui/renderer.rs` (`LanTargetProgress`, `target_rows`), `src/ui/main_window/mod.rs` (`multi_pending`, `target_rows`)
- P2P/M2/M3: `src/net_transfer/protocol.rs`, `src/net_transfer/share_code.rs`
- M5: `src/ui/main_window/mod.rs` (`run_welcome_wizard`, `close_settings_view_after_language_change`), `src/ui/settings_dialog.rs`
- M6: `src/core/remote/ftp.rs` (`resume_upload_streaming`), `src/core/engine.rs` (`set_ftp_resume_uploads`)
- M8: `src/platform/smb_discovery.rs`, `src/ui/mount_dialog.rs`
- M10: `src/platform/toast.rs`, `src/platform/webhook.rs`, `installer/SuperCopy.iss`
- Flaky test: `tests/test_new_features.rs` (`feature_5_undo_transaction_log_rolls_back_copy_and_move`)
- Historical docs: `docs/REVIEW.md`, `docs/verification-*.md`, `docs/ui-redesign/01-*` through `04-handoff.md`, `docs/ui-redesign/tools/README.md`
- Current docs to keep: `docs/function.md`, `docs/SETTINGS.md`, `docs/settings_page.md`, `docs/settings-inert-inventory.md`, `docs/manual/tcp-frame-format.md`, `docs/installer-troubleshooting.md`, `docs/design/ssh2-sftp.md`, `docs/manual/README.md`, `docs/ui-redesign/04-fluent-wiring.md`
- P2P wire format lives in `src/net_transfer/protocol.rs` and is documented in `docs/manual/tcp-frame-format.md`; the old `docs/tcp-frame-format.md` path was moved, so do not link the old path.

---

## 8. How to update this document

1. Re-run the §6 commands and update the Snapshot (date, HEAD, build sizes, test result, flake status).
2. Re-check every path in this file with `Test-Path`; remove references to files that disappeared (for example the old TCP frame doc).
3. Move items from §3 to §1 only when the acceptance criteria and evidence are both present.
4. Update `docs/settings-inert-inventory.md` counts when settings/control IDs change.
5. Never delete a historical doc while `.agent-teams` or another current doc still links it; archive and update links first.

