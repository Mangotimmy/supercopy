# Verification: install / CLI / scheduler / settings runtime scenarios (t13)

**Date:** 2026-11-11 01:15–01:25 (Asia/Taipei), workspace `C:\Users\mangoau\Desktop\supercopy`,
host `LAPTOP-MANGO` (NTFS `C:`), `rustc/cargo 1.99.1`.
**Purpose:** the runtime half of the final gate whose build/test half is recorded in
[`verification-report.md`](verification-report.md).
**Source edits:** none. Every scenario was driven through the packaged binary
(`dist\SuperCopy.exe`, built by `build.ps1 -SkipTests`) and the shipped scripts.
**Evidence:** `target\final-gate\install.log`, `target\final-gate\selftest.log`,
`out\final-gate\` fixtures; the successful-scheduler task and the test `jobs.json` were removed
afterwards (cleanup list at the end).

---

## 1. Scenario matrix

| Scenario | Command | Exit | Observed |
|----------|---------|-----:|----------|
| Uninstall (script) | `.\install.ps1 -Uninstall` | 0 | removed Start Menu shortcut, `HKCU\…\Uninstall\SuperCopy`, `%LOCALAPPDATA%\Programs\SuperCopy`; **settings kept**; SuperCopy shell-verb keys after = 0 |
| Install (script) | `.\install.ps1 -SourceExe dist\SuperCopy.exe -SkipSignatureCheck` | 0 | installed exe (2,236,928 bytes = `dist` size), 2 manual PDFs, Start Menu shortcut, uninstall entry (`SuperCopy 1.0.0`), generated `uninstall.ps1`, **8** SuperCopy shell-verb keys (`*`, `Directory\Background`, `Directory`, `Drive`, each with its `command` key) |
| Installed app selftest | `%LOCALAPPDATA%\Programs\SuperCopy\SuperCopy.exe --selftest` | 0 | same headless suite as the packaged binary |
| App `--install` CLI | `dist\SuperCopy.exe --install` | 1 | honest failure: `cannot write "…\Programs\SuperCopy\SuperCopy.exe": Access denied (os error 5)`; installation left intact (host limitation §4.1) |
| App `--uninstall` CLI | `dist\SuperCopy.exe --uninstall` | 1 | honest failure: cannot remove SendTo shortcut / Start Menu shortcut / installed exe (same host limitation); installation left intact, settings kept |
| Unattended job (success) | `/job=FinalGateJob` with isolated jobs/log env | 0 | `dst\src\a.txt` (7 B) and `dst\src\b.txt` (7 B) copied; job log `exit=0 state=Completed` |
| Unattended job (invalid destination) | `/job=FinalGateBadDest` | 1 (0.1 s) | job log `exit=1 state=failed reason=the transfer did not start` |
| Unattended job (missing source) | `/job=FinalGateMissing` | **none — hang** | job log stops at `run started`; killed after 400+ s — **F1** |
| Task Scheduler round trip | `schtasks /Create|/Run|/Query|/Delete` on `SuperCopy_FinalGateSched` | 0 / 0 / 0 / 0 | task ran (`Last Run Time 01:19:50`, `Last Result: 0`), destination `dst\src\sched.txt` (23 B) copied, task deleted (`/Query` afterwards exit 1) |
| Settings round trip (runtime) | inside `--selftest` | 0 | writes a probe `Settings` to `target\selftest-settings\run-<pid>\settings.json`, reloads it and compares six fields |
| Settings persistence (suite) | `tests\test_settings.rs` | 0 | 7/7 including `settings_save_works_in_the_real_appdata_directory` |
| CLI: unknown/malformed args | `--bogus --unknown=value --selftest` | 0 | unknown switches stay ignored, the selftest still runs |
| CLI: missing `--paste` destination | `--paste --selftest` | 0 | reported as a status line by design (the option-level error is covered by `test_cli_options::paste_without_destination_is_an_honest_error`) |
| CLI: `--dest` + `--no-confirm` | `--selftest --dest <dir> --no-confirm` | 0 | switches applied, selftest runs, no prompt |

## 2. Install / uninstall detail

Pre-existing state on this host before the cycle: installed exe, Start Menu shortcut, uninstall
entry and 7 SuperCopy registry keys under `HKCU\Software\Classes`. `install.ps1 -Uninstall`
removed the shortcut, the uninstall entry, the install folder and the app's own verbs
(`--uninstall-shell`, 0 keys left) while keeping `%APPDATA%\SuperCopy`. `install.ps1` then
re-installed from `dist\SuperCopy.exe`; the resulting verb set is 8 keys (4 targets ×
key + `command`) because the current Settings enable the right-click copy/delete/paste and
directory/background/drive targets. The installed copy passes `--selftest` (exit 0), so the
packaged artifact runs from its install location, not only from the repository.

The app's own `--install` / `--uninstall` maintenance commands exercise the same
`ShellIntegration` code but do their file work **in the spawned process**; this host denies
spawned binaries writes under `%APPDATA%`/`%LOCALAPPDATA%` (see §4.1), so both fail with
`Access denied (os error 5)`. They fail honestly (nonzero exit, explicit error lines, no partial
removal), and `install.ps1` — a PowerShell process, not a spawned compiled binary — performs the
identical install/uninstall successfully. This is a host restriction, not a product regression.

## 3. Unattended `/job=` and Task Scheduler detail

### 3.1 Isolated job runs

Environment: `SUPERCOPY_JOBS_FILE=out\final-gate\job\jobs.json`,
`SUPERCOPY_JOB_LOG_DIR=out\final-gate\job\job-logs`, fixture sources/destinations under
`out\final-gate\job\` (deliberately outside the settings-excluded `target`/`obj`/`bin` folders).
Jobs used `"mode": "Copy (Overwrite)"`.

* **Success.** `/job=FinalGateJob` (two source files, `verify: true`) → exit 0; destination
  `dst\src\a.txt` and `dst\src\b.txt` exist with the source contents; log:
  `exit=0 state=Completed mode=Copy (Overwrite) completed=0 failed=0 skipped=0 bytes=0/0 …` — see
  **F2** below for the stale counters.
* **Honest validation failure.** `/job=FinalGateBadDest` (destination is an existing *file*) →
  exit 1 in 0.1 s; log:
  `exit=1 state=failed reason=the transfer did not start completed=0 failed=0 skipped=0 bytes=0/0 …`.
  This proves the unattended watchdog in `begin_shell_transfer` works once that function is
  reached.
* **Missing source → hang (F1).** `/job=FinalGateMissing` (source path does not exist) never
  exited; after 400 s the process was still alive (idle, hidden window) and was killed. The log
  contains only `run started …`; no `exit=` line is ever written.

### 3.2 Task Scheduler round trip

Using the app's own task naming/command contract (`platform\jobs.rs::scheduled_task_name` /
`build_task_run_value`, prefix `SuperCopy_`, `/TR "\"<exe>\" /job=\"<name>\""`):

```powershell
schtasks /Create /TN SuperCopy_FinalGateSched /TR '"…\dist\SuperCopy.exe" /job="FinalGateSched"' /SC DAILY /ST 02:00 /F   # exit 0
schtasks /Run    /TN SuperCopy_FinalGateSched                                                                                # exit 0
schtasks /Query  /TN SuperCopy_FinalGateSched /FO LIST /V   # Status: Ready, Last Run Time 01:19:50, Last Result: 0
schtasks /Delete /TN SuperCopy_FinalGateSched /F            # exit 0; a follow-up /Query exits 1 (not found)
```

The task launched the packaged binary with `/job=FinalGateSched`; the destination
`out\final-gate\sched\dst\src\sched.txt` (23 B) was copied, i.e. the scheduler → app → unattended
run path works for a valid job. The per-job log was not created under the real
`%APPDATA%\SuperCopy\job-logs` because of the host's `%APPDATA%` write restriction (§4.1); the
same code path writes the log correctly when `SUPERCOPY_JOB_LOG_DIR` points into the workspace
(proved in §3.1).

## 4. Findings and limitations

### 4.1 F1 (blocker) — `/job=` with no preloadable source never exits

Reproduction above (§3.1). Root cause: `preload_from_command_line`
(`src\ui\main_window\mod.rs:1329-1345`) only posts `MSG_BEGIN_SHELL_TRANSFER` when at least one source
path was added to the list (`shell_auto_start_pending = !self.entries.is_empty()`, `:1340`).
`begin_shell_transfer` (`:4400-4441`) — which contains the unattended watchdogs for "no source
items" (`:4409-4414`) and "the transfer did not start" (`:4422-4424`) — is therefore never
entered, and the hidden unattended window waits in the message loop with no timeout. A scheduled
task with an offline source therefore hangs instead of failing.

Owner fix suggested in the verification report: when `self.unattended` and the preload produced
no entries, call `finish_unattended(1, "state=failed reason=the job has no source items")`
directly after `apply_job_definition`/preload.

### 4.2 F2 (low) — job-log counters stale on fast completions

`finish_unattended` (`src\ui\main_window\mod.rs:1601-1640`) formats `completed/failed/skipped/bytes`
from `self.progress` at the moment the terminal state message is handled. For a two-file copy the
final progress snapshot had not arrived, so the log says `completed=0 … bytes=0/0` although the
files were copied and `state=Completed` (exit 0). Exit code and state are correct; only the
counters are misleading. Suggested fix: format the terminal counts from the engine's final
`CopyProgress` (state-change payload / `engine.progress()`).

### 4.3 Observation (low) — jobs.json with a UTF-8 BOM is reported as "job not found"

An early run wrote the test `jobs.json` with a BOM; `parse_jobs` requires the trimmed text to
start with `[`, so the BOM-made file parsed as empty and `/job=FinalGateJob` exited 1 with
`Scheduled job 'FinalGateJob' was not found in jobs.json.` Re-writing the same file BOM-less made
it work. The app writes its own jobs.json without a BOM, so this only affects hand-edited files;
a "jobs.json could not be parsed" message would be more honest than "job not found". Not a gate
blocker.

### 4.4 Environment limitations (not product defects)

1. **Spawned binaries cannot write under `%APPDATA%`/`%LOCALAPPDATA%` on this host**
   ([`verification-test-harness.md`](verification-test-harness.md) §2.5, `Access Denied` code 5).
   Consequences: (a) the real `%APPDATA%\SuperCopy\job-logs` log is not created (silent by
   design — job logging must never fail a run); use `SUPERCOPY_JOB_LOG_DIR` for runtime
   assertions. (b) The app's own `--install`/`--uninstall` report `Access denied (os error 5)`
   and exit 1; `install.ps1` performs the same install/uninstall successfully.
2. A runtime scenario re-serialized `%APPDATA%\SuperCopy\settings.json` (mtime changed to
   2026-11-11 01:21:36; 122 keys). Values were preserved — `filterIncludeFiles "*"`, the same
   exclude folders (including `target`, which is why the copy-selftest fixture must live under
   `out\`), `workers 32`, `maxProcs 3`, `language zh-hk`, `shellEnabled true`. The settings test
   suite (7/7, including the real-AppData save test) is green.

## 5. Cleanup performed

* Deleted the test `%APPDATA%\SuperCopy\jobs.json` (the file did not exist before this gate).
* Deleted the `SuperCopy_FinalGateSched` scheduled task (`schtasks /Delete`, verified gone).
* Ran `install.ps1 -Uninstall` then `install.ps1` so the host ends with the app installed from the
  fresh `dist` build (exe, manual, shortcut, uninstall entry, 8 verbs) — the same installed state
  the host had before the gate.
* Kept the evidence: `target\final-gate\*.log`, `out\final-gate\job`, `out\final-gate\sched`,
  `out\final-gate\copy-src|copy-dst`, `out\final-gate\move-src|move-dst`.
### 4.5 t22 resolution

F1 is fixed: `run()` fails an unattended run whose source list stayed empty
(`src\ui\main_window\mod.rs:10374-10390`). Re-verified with
`dist\SuperCopy.exe /job=T22Missing` -> exit 1 in 1.2 s and the job log line
`exit=1 state=failed reason=the job has no source items`; a valid two-file job still exits 0 with
`completed=2` (F2 fixed too), and a BOM-prefixed `jobs.json` is read (F3 fixed). See
[`verification-report.md`](verification-report.md) §6 for the details.
---

## 6. Attempt 2 re-run (post-t22, 2026-11-11 01:30–01:45) — all scenarios green

Re-run after t22 fixed the unattended no-source hang (F1), the stale job-log counters (F2) and the
BOM-prefixed `jobs.json` parsing (F3). Same method as §1; packaged binary rebuilt from the fixed
tree (`dist\SuperCopy.exe` 2,237,440 bytes, SHA-256 `a57c8aeb…`). No source edits.

| Scenario | Command | Exit | Observed |
|---|---|---|---|
| Uninstall (script) | `.\install.ps1 -Uninstall` | 0 | installed dir, Start Menu shortcut, uninstall entry and all SuperCopy verbs removed (0 keys); `settings.json` kept |
| Install (script) | `.\install.ps1 -SourceExe dist\SuperCopy.exe -SkipSignatureCheck` | 0 | exe 2,237,440 B, 2 manual PDFs, shortcut, uninstall entry (`SuperCopy 1.0.0`), `uninstall.ps1`, **8** verb keys |
| Installed app selftest | `%LOCALAPPDATA%\Programs\SuperCopy\SuperCopy.exe --selftest` | 0 | headless suite green from the install location |
| Unattended job (success) | `/job=A2Valid` (2 files, verify; isolated jobs/log env) | 0 | dest files copied; log `completed=2 failed=0 skipped=0 bytes=28/14` |
| Unattended job (invalid destination) | `/job=A2BadDest` | 1 (0.14 s) | log `exit=1 state=failed reason=the transfer did not start` |
| **Unattended job (missing source)** | `/job=A2Missing` | **1 (0.15 s)** | log `exit=1 state=failed reason=the job has no source items` — **F1 fixed** (was a >400 s hang) |
| BOM-prefixed jobs.json | all three jobs above used bytes `EF BB BF 5B…` | — | all jobs found and executed — **F3 fixed** |
| Task Scheduler round trip | `schtasks /Create|/Run|/Query|/Delete` on `SuperCopy_A2Sched` | 0 / 0 / 0 / 0 | `Last Run Time 11/11/2026 01:35:27`, `Last Result: 0`; destination `sched.txt` (24 B) copied; task deleted (follow-up `/Query` exits 1) |
| Settings round trip | inside `--selftest` (+ `tests\test_settings.rs` in gate 1) | 0 | save/load round-trip green; `settings.json` byte-identical (SHA-256 `B1ABA60C…`) after the cycle |
| CLI probes | `--bogus --unknown=value --selftest`; `--selftest --dest <dir> --no-confirm` | 0 | unknown switches ignored, switches applied, selftest green |

**Findings:** none. The t13 blocker (F1) and both follow-ups (F2/F3) are verified fixed; the two
environment limitations recorded in §4.1 (spawned-binary `%APPDATA%` writes, and therefore the
app's own `--install`/`--uninstall`) are unchanged and the scripted installer path covers them.

**Cleanup:** the test `%APPDATA%\SuperCopy\jobs.json` and the `SuperCopy_A2Sched` task were
removed; no SuperCopy processes or tasks remain; the host ends with the app installed from the
current `dist` build. Evidence: `target\final-gate\attempt2-unattended.log`,
`attempt2-install.log`, `attempt2-selftest.log`; fixtures under `out\final-gate\attempt2\`.