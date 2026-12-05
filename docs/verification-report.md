# Final verification report (t13 final gate)

**Date:** 2026-11-11 01:00–01:25 (Asia/Taipei), workspace `C:\Users\mangoau\Desktop\supercopy`,
host `LAPTOP-MANGO`, volume `C:` = NTFS.
**Toolchain:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1 (5f94df478 2026-08-27)`.
**Scope:** the single final gate for the gap-closure work (feature/limitation state is documented in
[`function.md`](function.md)): full test
suite, release build, packaging, `--selftest` (positive and negative), and the install / CLI /
scheduler / settings runtime scenarios (recorded in
[`verification-integration.md`](verification-integration.md)).
**Source edits:** none. Only this file and `verification-integration.md` were written.
**Evidence:** raw command logs are in `target\final-gate\` (`cargo-test-release-all-targets.log`,
`selftest.log`, `install.log`); runtime fixtures are in `out\final-gate\`.

**Status: GREEN — attempt 2 (post-t22), 2026-11-11 01:30–01:45.** All ten gates pass on the
fixed tree; the measurements are in §7. Sections 1–6 are the attempt-1 record (RED) and are kept
unchanged as history.

---

## 1. Gate result

| # | Gate | Command | Result |
|---|------|---------|--------|
| 1 | Full test suite (the only place it runs) | `cargo test --release --all-targets` | **exit 0** — 502 passed, 0 failed, 5 ignored, 33 test binaries |
| 2 | Release build | `cargo build --release` | **exit 0** |
| 3 | Packaging | `build.ps1 -SkipTests` | **exit 0** — `dist\SuperCopy.exe` 2,236,928 bytes, `dist\SuperCopyKeyGen.exe` 454,144 bytes, `dist\checksums.txt` written |
| 4 | Headless selftest (positive) | `dist\SuperCopy.exe --selftest` ×3 | **exit 0** every time (1.3 s each) |
| 5 | Headless selftest (negative) | `dist\SuperCopy.exe --selftest --fail-render` | **exit 1** — the renderer failure is detected and surfaced |
| 6 | Selftest real copy | `--selftest --copy-src <8 MiB file> --copy-dst <dir>` | **exit 0**, destination SHA-256 equals the source, 8,388,608 bytes |
| 7 | Selftest real move | `--selftest --sources <1 MiB file> --copy-dst <dir> --move` | **exit 0**, source removed, destination present |
| 8 | Install / uninstall / shell verbs / installed app | see integration report | **exit 0** for `install.ps1` install and uninstall, 8 shell verb keys, installed `--selftest` exit 0 |
| 9 | Scheduler create / run / query / delete | see integration report | **exit 0**, task ran (`Last Result: 0`), destination copied, task deleted |
| 10 | Unattended `/job=` success + honest failure | see integration report | success **exit 0**; invalid destination **exit 1**; **missing source hangs — see F1** |

**Gate verdict: RED.** Gates 1–9 are green. Gate 10 exposes a blocking unattended-mode defect
(F1 below): a `/job=` run whose sources cannot be preloaded never exits, so a scheduled task can
hang forever. F2 is a low-severity summary-reporting defect found in the same scenario.

---

## 2. Full suite (gate 1)

`cargo test --release --all-targets` — exit 0, 502 passed / 0 failed / 5 ignored:

| Binary | Passed | Ignored |
|--------|-------:|--------:|
| `unittests src\lib.rs` | 216 | 0 |
| `unittests src\main.rs`, `src\bin\keygen.rs` | 0 | 0 |
| `tests\test_activation.rs` | 3 | 0 |
| `tests\test_activation_e2e.rs` | 3 | 0 |
| `tests\test_cli_options.rs` | 16 | 0 |
| `tests\test_conflict_resolver.rs` | 3 | 0 |
| `tests\test_copy_engine.rs` | 28 | 0 |
| `tests\test_engine_settings.rs` | 10 | 0 |
| `tests\test_filter.rs` | 3 | 0 |
| `tests\test_ftp.rs` | 21 | 1 |
| `tests\test_i18n.rs` | 6 | 0 |
| `tests\test_instance_limit.rs` | 7 | 0 |
| `tests\test_job_queue.rs` | 6 | 0 |
| `tests\test_metadata.rs` | 2 | 0 |
| `tests\test_nfs.rs` | 12 | 0 |
| `tests\test_overlap_io.rs` | 8 | 0 |
| `tests\test_path_utils.rs` | 4 | 0 |
| `tests\test_remote_relay.rs` | 24 | 0 |
| `tests\test_scan_job.rs` | 14 | 1 |
| `tests\test_scheduler.rs` | 9 | 0 |
| `tests\test_settings.rs` | 7 | 0 |
| `tests\test_sftp.rs` | 9 | 1 |
| `tests\test_shell_integration.rs` | 21 | 0 |
| `tests\test_speed_display.rs` | 6 | 0 |
| `tests\test_ssh2.rs` | 14 | 1 |
| `tests\test_state_machine.rs` | 5 | 0 |
| `tests\test_symlink_policy.rs` | 9 | 0 |
| `tests\test_tls.rs` | 10 | 1 |
| `tests\test_tray.rs` | 1 | 0 |
| `tests\test_update_entitlement.rs` | 13 | 0 |
| `tests\test_updater.rs` | 4 | 0 |

The 5 ignored tests are deliberate: the four live-NAS probes (`live_ftp_tls`,
`live_ftps_reference_nas`, `live_sftp_v3_reference_nas`, `live_ssh2_reference_nas`) need real
network servers, and `large_tree_scan_reports_incremental_progress_without_blocking` creates
12,000 files (documented `#[ignore]`). The lib target (216 tests) is included because t11 removed
`test = false`; t18 fixed the ten ssh failures that had kept it red.

## 3. Build and packaging (gates 2–3)

```
cargo build --release            -> exit 0
build.ps1 -SkipTests             -> exit 0
  [*] Source: dist\SuperCopy.exe ... (2,236,928 bytes / 2.13 MB)
  dist\SuperCopy.exe      SHA-256 cae2d4484eef60449a56310aa7895ee17f0f4d6643d89a257e7605896b3a965b
  dist\SuperCopyKeyGen.exe SHA-256 e3dea59f29200a240cfd18bd4043dec23d6cf4f171a5f42172830b71d70075af
```

`build.ps1 -SkipTests` is a real build + package step (it does not run tests): it compiled the
release profile, copied the binary and key generator into `dist\`, and rewrote
`dist\checksums.txt`. The packaged binary is the one used for gates 4–10.

## 4. Selftest matrix (gates 4–7)

All runs used the packaged binary and a .NET `Process` (not `Start-Process`, which blocked on this
host when shell-executing a GUI binary from a background job).

| Run | Exit | Elapsed | Evidence |
|-----|-----:|--------:|----------|
| `--selftest` #1 | 0 | 1.3 s | `target\final-gate\selftest.log` |
| `--selftest` #2 | 0 | 1.3 s | same |
| `--selftest` #3 | 0 | 1.3 s | same |
| `--selftest --fail-render` | 1 | 1.2 s | negative control: "selftest FAILED" |
| `--selftest --copy-src …\input.bin --copy-dst …` (8 MiB) | 0 | 1.5 s | destination SHA-256 = source, 8,388,608 bytes |
| `--selftest --sources …\move.bin --copy-dst … --move` (1 MiB) | 0 | 1.5 s | source gone, destination present |

The selftest itself exercises rendering (S_OK per frame), command-line switch parsing, the
Settings save/load round-trip through the real file API, the tray add/modify/delete and
TaskbarCreated re-registration, hide/show, DPI/resize pumping, and the real copy path with a
byte-for-byte destination comparison.

**Caveat found while running the copy selftest (observation, not a code defect).** The copy
selftest is subject to the persisted filter settings. On this host `settings.json` excludes the
folders `.git;.svn;node_modules;target;obj;bin;$RECYCLE.BIN;System Volume Information`, so a
fixture created under `target\` is filtered out and the selftest fails with
`selftest FAILED: engine did not complete: state Ready` (the scan legitimately produced zero
items). The same run under `out\final-gate\` passes. Anyone re-running the gate must place the
selftest fixture outside filtered folders (or clear the filters).

## 5. Findings

### F1 (blocker, unattended mode) — `/job=` hangs forever when no source can be preloaded

*Reproduction:* `dist\SuperCopy.exe /job=FinalGateMissing`, where the job's `source` points at a
non-existent path, with `SUPERCOPY_JOBS_FILE`/`SUPERCOPY_JOB_LOG_DIR` isolated. The job log stops
at `run started`; the process produced no exit for 400+ s and had to be killed. A job with a
valid source, or with a valid source but an impossible destination, is fine (the latter exits 1 in
0.1 s with `state=failed reason=the transfer did not start`).

*Root cause (read-only analysis):* `MainWindow::preload_from_command_line`
(`src\ui\main_window\mod.rs:1329`) sets `shell_auto_start_pending = !self.entries.is_empty()`
(`:1340`) and only posts `MSG_BEGIN_SHELL_TRANSFER` when that is true. With every source missing,
no message is posted, `begin_shell_transfer` (`:4400`) is never entered, and none of its
unattended watchdogs (`src\ui\main_window\mod.rs:4404-4431`) run. The hidden unattended window then
sits in `run_message_loop` forever: there is no timeout or exit path.

*Impact:* a scheduled `/job=` task whose source is offline/unplugged/renamed never finishes, so
Task Scheduler cannot record a result (it only stops at the separate "Stop task after X hours"
policy, if configured). This contradicts the documented unattended contract ("headless, no
prompts/dialogs, exit code from the run result") and the failure-path intent encoded in
`begin_shell_transfer`.

*Suggested fix (owner):* after `apply_job_definition`/preload, when `self.unattended &&
self.entries.is_empty()`, fail immediately with `finish_unattended(1, "state=failed reason=the job
has no source items")` — the same line `begin_shell_transfer` already uses — instead of relying on
a message that is never posted.

### F2 (low, reporting) — unattended job log counters are stale for fast completed runs

*Evidence:* the successful isolated job copied two files and exited 0, but its log line was
`exit=0 state=Completed mode=Copy (Overwrite) completed=0 failed=0 skipped=0 bytes=0/0 …`.
`finish_unattended` (`src\ui\main_window\mod.rs:1601-1640`) builds the line from `self.progress` when
the terminal state message arrives, which can precede the final progress snapshot; the
compensating `completed_files.max(total_files)` also sees 0/0. The exit code and `state=Completed`
are correct; only the counters are misleading.

*Suggested fix (owner):* take the terminal `CopyProgress` snapshot from the engine
(`self.engine.progress()` / the state-change callback payload) before formatting the job-log line.

### Environment limitations (not product defects, recorded for reproducibility)

1. **`%APPDATA%` writes from spawned binaries are denied on this host** (documented in
   [`verification-test-harness.md`](verification-test-harness.md) §2.5). Consequence: the
   unattended job log is **not** created under the real `%APPDATA%\SuperCopy\job-logs`; it is
   created when `SUPERCOPY_JOB_LOG_DIR` points inside the workspace (proved). The failure is
   silent by design (`append_job_log` must never fail a run).
2. **The app's own `--install` / `--uninstall` CLI cannot write `%APPDATA%`/`%LOCALAPPDATA%` from a
   spawned process on this host** (`Access denied (os error 5)`); both report the failure honestly
   with a nonzero exit code and leave the previous installation intact. The scripted
   `install.ps1` path (PowerShell, not a spawned compiled binary) succeeds and is what the
   integration report uses for the install scenario.
3. A runtime scenario re-serialized `%APPDATA%\SuperCopy\settings.json` (mtime changed,
   canonical 122-key file). All observed values were preserved — `filterIncludeFiles "*"`, the
   same exclude list, `workers 32`, `maxProcs 3`, `language zh-hk`, `shellEnabled true` — and the
   settings test suite (including `settings_save_works_in_the_real_appdata_directory`) is green.

## 6. Re-verify

```powershell
cargo test --release --all-targets        # gate 1: expect 502 passed / 0 failed / 5 ignored
cargo build --release                     # gate 2
.\build.ps1 -SkipTests                    # gate 3: dist\ + checksums
.\dist\SuperCopy.exe --selftest           # gate 4: expect exit 0 (repeat 3x)
.\dist\SuperCopy.exe --selftest --fail-render   # gate 5: expect exit 1
# gate 6/7: put the fixture OUTSIDE the filtered folders (target/obj/bin/.git/...):
.\dist\SuperCopy.exe --selftest --copy-src .\out\final-gate\copy-src\input.bin --copy-dst .\out\final-gate\copy-dst
.\dist\SuperCopy.exe --selftest --sources .\out\final-gate\move-src\move.bin --copy-dst .\out\final-gate\move-dst --move
# gates 8-10: see verification-integration.md
```

---

## 6. Resolution of F1/F2/F3 (task t22, 2026-11-11)

The three findings above were fixed and re-verified without touching any other behaviour:

| Finding | Fix | Verification |
|---|---|---|
| **F1** `/job=` with no preloadable source hung forever | `run()` now fails the unattended run right after `apply_job_definition` when the source list is empty: `finish_unattended(1, "state=failed reason=the job has no source items")` (`src\ui\main_window\mod.rs:10374-10390`). Every other unattended start path already funnels through `begin_shell_transfer`'s watchdogs (`:4404-4431`) or `start_scanned_run`/`fail_scan`. | `dist\SuperCopy.exe /job=T22Missing` (source path does not exist, isolated `SUPERCOPY_JOBS_FILE`/`SUPERCOPY_JOB_LOG_DIR`) -> **exit 1 in 1.2 s**; log: `exit=1 state=failed reason=the job has no source items ...` |
| **F2** unattended job-log counters stale | `finish_unattended` now formats `completed/failed/skipped/bytes` from the engine's terminal `CopyProgress` snapshot (`engine.progress()`) whenever the state is terminal, falling back to the UI snapshot otherwise (`src\ui\main_window\mod.rs:1611-1635`). | two-file `verify: true` job -> log `completed=2 failed=0 skipped=0 bytes=28/14`; the same job with `verify: false` -> `bytes=14/14`. (Bytes above the total with verification on are the documented `rateIncludesVerify` semantics: the verify pass counts toward the rate.) |
| **F3** a UTF-8 BOM made `jobs.json` parse as empty | `parse_jobs` strips a leading `U+FEFF` before the array check (`src\platform\jobs.rs:151-157`), with a lib unit test (`parse_jobs_ignores_a_utf8_bom`). | A BOM-prefixed `jobs.json` (bytes `EF BB BF`) was read at runtime: the missing-source job was found and failed with F1's message (not "job not found"), and the valid job ran. |

Verification commands: `cargo check --all-targets` (exit 0),
`cargo test --release --test test_scheduler` (9/9), `cargo test --release --lib platform::jobs`
(1/1), `build.ps1 -SkipTests` (exit 0, `dist\SuperCopy.exe` 2,237,440 bytes), and the two real
`/job=` runs above. The gate is green modulo a re-run of the t13 scenario table; the historical
sections 1-5 above are kept unchanged as the record of the red gate.
---

## 7. Attempt 2 re-run (post-t22, 2026-11-11 01:30–01:45) — GREEN

Task t22 fixed F1 (unattended no-source hang), F2 (stale job-log counters) and F3 (BOM-prefixed
`jobs.json`). This attempt re-ran the whole gate on the fixed tree. No source edits were made by
this attempt; only the two verification documents changed.

| Gate | Command | Result |
|---|---|---|
| 1 | `cargo test --release --all-targets` | **exit 0** — 33 binaries, **503 passed, 0 failed, 5 ignored** (lib **217**, integration 286). Log: `target\final-gate\cargo-test-attempt2.log` |
| 2 | `cargo build --release` | **exit 0** |
| 3 | `build.ps1 -SkipTests` | **exit 0** — `dist\SuperCopy.exe` 2,237,440 bytes (SHA-256 `a57c8aeb…`), `dist\SuperCopyKeyGen.exe` 454,144 bytes (SHA-256 `e025e3ff…`), checksums rewritten |
| 4 | `--selftest` ×3 | **exit 0** (2.8 s / 1.4 s / 1.4 s) |
| 5 | `--selftest --fail-render` | **exit 1** (failure detected and surfaced) |
| 6 | `--selftest --copy-src <8 MiB> --copy-dst <dir>` | **exit 0** (1.7 s), destination SHA-256 equals the source, 8,388,608 bytes |
| 7 | `--selftest --sources <1 MiB> --copy-dst <dir> --move` | **exit 0** (1.7 s), source removed, destination present |
| 8 | install / uninstall / installed app | **exit 0** both scripts; installed exe 2,237,440 bytes, 2 manual PDFs, 8 verb keys, uninstall entry 1.0.0; installed `--selftest` **exit 0**; `settings.json` byte-identical (SHA-256 `B1ABA60C…`) |
| 9 | scheduler create / run / query / delete | **exit 0** each; `Last Run Time 11/11/2026 01:35:27`, `Last Result: 0`; destination `sched.txt` (24 B) copied; task deleted |
| 10 | unattended `/job=` success + failures | **GREEN** — see below |

### 7.1 Unattended mode (the attempt-1 blocker, now fixed)

Isolated `SUPERCOPY_JOBS_FILE` / `SUPERCOPY_JOB_LOG_DIR`, pretty-printed `jobs.json` written with
a **UTF-8 BOM** (first bytes `EF BB BF`; F3 regression check). Each run is bounded by
`$p.WaitForExit(20000)` (the documented timeout command):

| Run | Exit | Elapsed | Job log |
|---|---|---|---|
| `A2Missing` (source path does not exist) | **1** | **0.15 s** | `exit=1 state=failed reason=the job has no source items …` |
| `A2Valid` (2 files, `verify: true`) | **0** | 0.19 s | `exit=0 state=Completed … completed=2 failed=0 skipped=0 bytes=28/14 …` |
| `A2BadDest` (destination is an existing file) | **1** | 0.14 s | `exit=1 state=failed reason=the transfer did not start …` |

`bytes=28/14` is the engine's documented `rateIncludesVerify` semantics (the verify pass counts
toward the transfer rate); `completed=2` is correct, so F2's stale `0/0` is gone. The BOM-prefixed
`jobs.json` was parsed normally, so F3 holds at runtime as well as in the lib unit test.

### 7.2 Residual observations (non-blocking, not introduced by this gate)

1. `parse_jobs` is line-oriented (one field per line, the format `serialize_jobs` writes). A
   hand-edited *compact* JSON object on one line parses to no jobs and is reported as
   "Scheduled job … was not found in jobs.json." This is independent of F3 and out of scope for
   t22; worth a note if hand-editing support is ever promised.
2. The per-job log is still not written under the real `%APPDATA%\SuperCopy\job-logs` on this
   host because spawned binaries cannot write `%APPDATA%` here (see §5 environment limitations);
   `SUPERCOPY_JOB_LOG_DIR` works and is what the runs above use.
3. The app's own `--install` / `--uninstall` CLI still hits the same host write restriction and
   exits 1 honestly; `install.ps1` is the working install path (gate 8).

**Verdict: GREEN.** All ten gates pass on the t22 tree. Evidence logs:
`target\final-gate\cargo-test-attempt2.log`, `attempt2-selftest.log`, `attempt2-unattended.log`,
`attempt2-install.log`; fixtures under `out\final-gate\attempt2\`.