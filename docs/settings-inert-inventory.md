# Settings & CLI inventory — final (zero unexplained rows)

Every persisted `Settings` field and every `CommandLineOptions` switch is either **consumed**, **removed**,
or **disabled in the UI with a translated reason**. Nothing on this list silently claims to work.

Verified **2026-12-23** against the working tree, after P0 fixes, M1/M4/M5/M6/M8/M10 milestones, and safety/UX/engine wiring updates.

Counts, re-verified in the same pass:

```powershell
(Select-String -Path src\platform\settings.rs  -Pattern '^\s*pub \w+:').Count                  # Settings fields = 229
(Select-String -Path src\ui\settings_dialog.rs -Pattern '^\s*const ID_\w+: i32 = \d+;').Count   # dialog ids      = 194
(Select-String -Path src\ui\main_window\mod.rs -Pattern '^\s*const MENU_\w+: u32 = \d+;').Count # menu commands   = 69
```

The earlier audit counted 125 fields and 126 dialog ids; the counts above are the current tree.
When a feature adds a persisted field, add it to §3 (consumed) and update these numbers — the guard
tests cover control-id uniqueness and the inert list, not these totals.

## 1. Remaining persisted fields with no engine effect (4, all explained)

These are the **only** fields whose value is persisted but not honoured by the engine. Each one keeps
its control visible but **disabled**, with a translated reason plus "not applied in this build"
(`settings.inert.*` in all six language tables). The guard
`tests/test_settings_dialog_control_ids.rs::inert_marks_match_the_unwired_settings` pins both the
list and its reasons, so adding a stale mark (or wiring a setting without removing its mark) fails a
test.

| Field | Definition | Control (id) — page | Why it cannot take effect | Disposition |
|---|---|---|---|---|
| `network_timeout_ms` | `settings.rs:70` | `ID_TIMEOUT` (1016) — Transfer | No consumer: FTP/WebDAV/SFTP use the site's advanced timeout, local copies have no network timeout. No wire task exists. | disabled + reason `settings.inert.network_timeout` |
| `delete_dirs_with_filter` | `settings.rs:256` | `ID_DELETE_DIRS_WITH_FILTER` (1092) — Filters | Forwarded to `CopyOptions` (`Select-String -Path src\ui\main_window\mod.rs -Pattern 'options.delete_dirs_with_filter'`) but the engine never reads it, so filtered Delete mode does not remove directories. | disabled + reason `settings.inert.delete_dirs_filter` |
| `shell_hook_default_dd` | `settings.rs:303` | `ID_SHELL_HOOK_DEFAULT_DD` (1118) — Integration | Wired when `SuperCopyShell.dll` is installed (`IPersistFile` + `IDropTarget` via `HKCU\Software\Classes\Directory\shellex\DropHandler`); disabled with `settings.inert.hook_default_dd` only when the Shell DLL is not installed. | enabled when Shell DLL installed |
| `balloon_notify_finish_minimized` | `settings.rs:308` | `ID_BALLOON_NOTIFY` (1125) — General | Wired in `MainWindow::notify_transfer_complete` when minimized (`IsIconic` / hidden to tray). | enabled (wired) |

`network_timeout_ms` and `balloon_notify_finish_minimized` have **zero** references outside
`settings.rs`/`settings_dialog.rs`; `delete_dirs_with_filter` has exactly the one forwarding write;
`shell_hook_default_dd` is read by the shell menu builder as described above. Re-verify:

```powershell
$files = Get-ChildItem src -Recurse -Filter *.rs |
  Where-Object { $_.Name -ne 'settings.rs' -and $_.Name -ne 'settings_dialog.rs' }
foreach ($p in 'network_timeout_ms','balloon_notify_finish_minimized',
               'delete_dirs_with_filter','shell_hook_default_dd') {
  $files | Select-String -Pattern ('\.' + $p + '\b') |
    ForEach-Object { '{0}:{1}: {2}' -f $_.Filename, $_.LineNumber, $_.Line.Trim() }
}
```

## 2. Removed fields (legacy JSON is still accepted)

| Removed field / key | Reason | Legacy handling |
|---|---|---|
| `sound_enabled` (`soundEnabled`) | Legacy multi-switch sound key superseded by `play_sounds` (scoped transfer/warning/error system tones; routine info dialogs stay silent per `AGENTS.md` #3). | `from_json` reads and ignores the key. |
| `sound_on_error` (`soundOnError`) | Superseded by the single `play_sounds` setting (error/warning dialogs play system tones when `play_sounds` is on). | `from_json` reads and ignores the key. |
| `sound_on_complete` (`soundOnComplete`) | Superseded by `play_sounds`. | `from_json` reads and ignores the key. |
| `test_creation_mode` (`testCreationMode`) | FastCopy diagnostic with no consumer; its General-page control was removed in t2. | `from_json` reads and ignores the key. |
| `verify_algorithm` (`verifyAlgorithm`) | Superseded by `hash_algo`; kept as a documented legacy arm in `from_json`. | Already tolerated before this pass. |

An old `%APPDATA%\SuperCopy\settings.json` still loads: the parser ignores unknown keys, and the
legacy keys above have explicit read-and-discard arms. `tests/test_settings.rs::removed_legacy_keys_are_accepted_and_ignored`
pins that tolerance. `verifyAlgorithm` remains the precedent for that pattern.

## 3. Closed rows — previously dead/forwarded, now consumed

These were on the original inventory; each now has a real reader. Evidence command per group:

| Group | Fields | Consumer evidence |
|---|---|---|
| Direct I/O | `direct_io_enabled`, `direct_io_threshold_bytes` | `engine.rs::direct_io_eligible` gates the unbuffered path (`-Pattern 'direct_io_eligible'`) |
| Symlinks | `symlink_policy` | `engine.rs` reads `options.symlink_policy`; scanner follows the policy |
| Non-stop / verify | `non_stop`, `verify_perfect`, `log_src_hash` | `engine.rs` (`options.non_stop`, `options.verify_perfect`); `core/transfer_log.rs` (`log_src_hash`) |
| Scanning | `large_fetch`, `estimate_mode` | `engine.rs` estimate pre-scan and `FIND_FIRST_EX_LARGE_FETCH`; `ui/main_window/mod.rs` `ScanRequest.large_fetch` |
| Logging | `log_verbosity`, `history_count`, `error_log_enabled`, `log_acl_errors`, `log_ads_errors` | `core/transfer_log.rs::TransferLogConfig` from `CopyOptions`; engine ACL/ADS diagnostics |
| Buffers | `buffer_bytes`, `io_unit_mb` | `CopyOptions::io_chunk_bytes()` (one helper for every worker allocation) |
| Overlapped I/O | `overlap_io_num`, `no_overlap_removable` | `engine.rs` (`options.overlap_io_num`, `options.no_overlap_removable`) |
| Cross-process | `max_procs`, `no_wait_procs` | `main_window/mod.rs::acquire_run_slot` (`limit_for_run`) |
| Speed display | `speed_display_mode`, `speed_src_enabled`, `speed_dest_enabled`, `speed_both_enabled` | `main_window/mod.rs` renders the status strip from these |
| Shell integration | `shell_enabled`, `shell_sub_menu`, `shell_dd_sub_menu`, `shell_hook_default_dd`, `shell_dd_confirm_every_time`, `shell_no_confirm_ops`, `shell_no_top_win11`, `shell_copy_mode`, `shell_auto_close`, `shell_run_in_tasktray`, `shell_move_no_overwrite`, `shell_no_confirm_del`, `shell_right_click_*`, `shell_dd_copy/move` | `platform/shell.rs::build_menu_with_settings` & `set_default_drop_handler`; `shell-extension/src/lib.rs` (`IPersistFile` + `IDropTarget`); `main_window/mod.rs::apply_command_line_options` honours the emitted flags |
| FTPS session reuse | `reuse_tls_session` | `ftp.rs::plan_data_tls` reuses the control connection's Schannel credential on PROT P data channels (`-Pattern 'plan_data_tls'`); the Advanced checkbox is enabled again |
| Fixed WAN share-code port | `lan_share_code_port` | `ui/main_window/mod.rs` passes it to `share_code.rs::start_wan_persistent_share_sender`, which binds exactly that port (`-Pattern 'lan_share_code_port'`); `net_transfer/discovery.rs::plan_wan_nat` opens it with NAT-PMP/PCP/UPnP |

`shell_hook_default_dd` is the only shell switch that cannot be applied, and it is listed in §1 with
its reason. All other persisted fields have a reader.

## 4. CLI switches — zero inert

Every parsed `CommandLineOptions` switch is applied. The reader table from the original audit stays
accurate: `--selftest`/`--self-test`, `--fail-render`, `--settings-dialog`, `--sources`,
`--move`, `--move-no-overwrite`, `--delete`, `--no-confirm-del`, `--auto-close`, `--tray`,
`--paste`, `--dest [dir]`, `--copy-src`/`--copy-dst`, `/job=<name>`, `--install-shell`,
`--uninstall-shell`, `--install`, `--uninstall`, plus the headless & automation flags:
`--journal <path>`, `--undo-log <path>`, `--undo <path>`, `--diff-preview`, `--json-progress`,
`--manifest-create <path>`, `--manifest-scrub <path>`, `--auto-pause-network`, `--preflight`,
`--dedupe`, `--portable`, `--report-html <path>`, `--report-csv <path>`. Re-verify with:

```powershell
Select-String -Path src\ui\main_window\mod.rs -Pattern 'pub struct CommandLineOptions' -Context 0,70
Select-String -Path src\main.rs -Pattern 'install_shell|uninstall_shell|install_app|uninstall_app'
```

## 5. Dialog control ids — unique and routed

The four Advanced-page collisions from the original audit (`ID_DRIVE_LIST`/`ID_HISTORY_COUNT` = 1095,
`ID_BTN_DRIVE_ADD_PARALLEL`/`ID_ERROR_LOG` = 1096, `ID_BTN_DRIVE_ADD_GROUP`/`ID_LOG_ACL_ERRORS` = 1097,
`ID_BTN_DRIVE_REFRESH`/`ID_LOG_ADS_ERRORS` = 1098) and the two sound/shell collisions (1100/1101) are
gone. `tests/test_settings_dialog_control_ids.rs` now fails on any duplicate id and proves each id
reaches exactly one handler. Re-verify:

```powershell
cargo test --release --test test_settings_dialog_control_ids
```

## 6. Related UI-honesty guarantees

- `settings.inert.*` reasons are defined in **all six** language tables and guarded by
  `tests/test_i18n.rs::inert_reasons_are_translated_in_all_six_languages`.
- A disabled check row cannot be toggled through its still-enabled label
  (`IsWindowEnabled` guard in `handle_command`).
- The CPU-affinity labels describe the real worker-pinning behaviour (no fictional R/W split), also
  guarded in `test_i18n`.
- Accessibility: every owner-drawn dialog answers `WM_GETOBJECT` and names its controls; the main
  window exposes its own `IAccessible` snapshot. Guard:
  `tests/test_settings_dialog_control_ids.rs::accessible_names_are_wired_for_the_owner_drawn_dialogs`.

## 7. Re-verify everything in this file

```powershell
cargo check --all-targets
cargo test --release --test test_i18n
cargo test --release --test test_settings_dialog_control_ids
cargo test --release --test test_settings
```


### Transfer and storage additions

| Control or switch | Default | Consumer |
| --- | --- | --- |
| Advanced · Online-only files (`cloudPlaceholderPolicy`) | Download on access | `MainWindow::start_scanned_run` passes Hydrate, Skip or Fail to `Shared::process_file_item`. This checks file attributes before opening. It does not prevent directory enumeration by cloud providers. |
| Advanced · Read optical media sequentially (`enhancedMedia`) | Off | `resolve_queue_limit` and `acquire_queue_gate_cached` limit optical sources to one reader. |
| Agent CLI `copy --mode stream` | Explicit | `CopyEngine::start_streaming` and `JobProducer::scan`. Copies only. A scan error leaves committed files in place. |
| Agent CLI `extract --archive <path> --dest <dir>` | Explicit | `transfer_source::extract_archive` handles ZIP, 7z and TAR.ZST. Existing files are never replaced. |
| LAN · Host Wi-Fi Direct | Explicit | `p2p::Controller::start`. The peer enters the host's v3 code. BLE supplements discovery during pairing. Hardware and firewall validation pending. On Windows 7 the two direct-radio controls are disabled and the interface explains that they require Windows 10 or later. |
| LAN · Mobile Hotspot | Explicit | Uses a Windows tethering profile, binds the direct session to the hotspot interface and reuses v3 encrypted file transfer. Hardware validation pending. |
| Remote Sites · Resume FTP uploads | Existing stored value | Both Settings interfaces expose the existing FTP resume option on Remote Sites. The persistence key and FTP engine behavior stay the same. |
| Job Manager · Allow unattended Sync deletion (`allowSyncDelete`) | Off (`false`) | `MainWindow::start_scanned_run` sets `options.sync_delete_confirmed` from `JobDefinition::allow_sync_delete` for `/job=` runs; defaults safe (skips extra deletions and logs warning when false). |
| CopyEngine · Sparse / Encryption / Delta / Bandwidth Schedule | `preserve_sparse = true`, others explicit | `CopyEngine::process_file_item` preserves NTFS/ReFS sparse extents (`FSCTL_QUERY_ALLOCATED_RANGES`/`FSCTL_SET_SPARSE`), streams AES-256-GCM when `encrypt_passphrase` is set, runs rolling delta copy when `enable_delta_copy` is enabled, and applies `bandwidth_schedule` rate caps in `CopyEngine::start`. |
| CopyEngine · Recycle Bin & Interactive Conflict Prompt | Local Recycle Bin opt-in (default checked in UI); `ConflictPolicy::Ask` | `browser::recycle_local_entry` (`SHFileOperationW` `FOF_ALLOWUNDO`) wired into browser delete and `DeleteAll`; `conflict_prompt` marshals worker prompts onto UI thread with "Apply to all" batch memory. |
| Main Window · Automatic Post-Scan Preflight, Resume Journal, Network Auto-Pause & Tools | Active for interactive runs | Blocks FAT32 >4 GiB / NT >32,767 / illegal names / case collisions; warns on SMART failure & OneDrive hydration; persists `active_resume.journal` with startup detection; auto-pauses remote/UNC runs via `NetworkGuard`; exposes off-thread Pack SFX, Pack ISO, and WebDAV Loopback Mount. |
| LAN · Easy Hotspot Password (`hotspotCustomPassword`), Mobile Share Standby (`mobileShareAutoStart`), Quick Save (`mobileShareQuickSave`), LocalSend Port (`localsendPort`) | `""` (auto 8-char easy), `false`, `false`, `53317` | Consumed by `p2p::hotspot::start`, `MainWindow::on_initial_layout`, `MobileShareController`, and `LocalSendServer`; exposed in both Win32 Settings Dialog (`ID_LAN_HOTSPOT_PASSWORD..ID_LAN_LOCALSEND_PORT`) and D2D Settings view plus LAN workspace toggle buttons. |
| Startup & Daily-Use Essentials (`startWithWindows`, `startMinimizedToTray`, `singleClickTrayToggle`, `confirmExitDuringTransfer`, `openDestOnComplete`, `autoClearCompleted`, `rememberLastTab`, `lastActiveTab`, `globalHotkeyEnabled`, `globalHotkey`, `clipboardQuickPastePrompt`) | `false`, `false`, `true`, `true`, `false`, `false`, `true`, `0`, `false`, `"Ctrl+Alt+S"`, `true` | Consumed by `platform::autostart::sync_for_current_exe`, `MainWindow::run` / `start_in_tray`, `on_tray_message`, `on_close`, transfer completion handler (`ShellExecuteW` + auto-clear), `navigate_to` tab restore, `platform::hotkey` (`WM_HOTKEY`), and Transfers empty-state clipboard quick-paste pill; 1:1 parity across `settings_view.rs` and `settings_dialog.rs` (`1320..=1332`). |

Interactive replacements use verified sibling versions under `.supercopy_versions` when an existing regular file has to be replaced. Windows File History is requested once per interactive run with replacements. The Windows service does not provide a per-file receipt. Unattended jobs do not open a confirmation dialog or enable this policy implicitly.

The .scmanifest format includes BLAKE3 and SHA-256 from one read per file. The .sha256 extension writes standard checksum lines. The UI's .supercopy.sha256 file retains NDJSON compatibility. Export records an unverified snapshot for a separate verification pass.
