# SuperCopy - Adversarial Code Review

Owner: reviewer (task-2 first pass, task-4 second pass, task-5 third pass, task-6 fourth pass,
task-7 fifth pass, task-8 final micro-round, task-9 test-determinism round, task-11 UI Phase 1,
task-13 re-check, task-16 Phase 2 Part 1, task-18 Phase 2 Part 2, task-20 Part 2 re-check).
Write scope: docs/ only. Audit date: 2026-10-20, Asia/Taipei. Eleven snapshots:
- FIRST pass: src/core frozen 21:05:16 (task-1 final); sections 2-7 keep its line numbers.
- SECOND pass (task-4): src/core 21:22:36 (task-3 final); sections 8.1-8.5, binary 21:23:27.
- THIRD pass (task-5): src/core 21:37:04, test binary 21:38:24; section 8.6.
- FOURTH pass (task-6): src/core 21:46:56, test binary 21:50:54; section 8.7.
- FIFTH pass (task-7): src/core 21:55:37, test binary 22:00:45; section 8.8.
- SIXTH pass (task-8): src/core 22:03:09, tests/CMake 22:03:57, test binary 22:07:43;
  section 8.9 and the P2-47 row use its line numbers.
- SEVENTH pass (task-9, tests only): src/core unchanged 22:03:09, tests 22:11, test binary
  22:15:51; section 8.10 and the P2-32 status use its line numbers.
- UI PHASE 1 (task-11): src/main.cpp 22:36:57, src/ui 22:19-22:39, CMakeLists 22:23:23,
  SuperCopy.exe 22:42:42; section 9 uses its line numbers. Engine API unchanged.
- UI PHASE 1 RECHECK (task-13): src/ui 22:50-23:01, SuperCopy.exe 23:05:18; section 9.4
  re-checks the fixed items and supersedes the statuses in 9.1/9.3.
- PHASE 2 PART 1 (task-16): src/core/Settings.* 23:28-23:29, src/ui/TrayIcon.* 23:36,
  src/ui/SettingsDialog.* 23:32-23:36, MainWindow 23:36, SuperCopy.exe 23:38:24; section 10
  uses its line numbers.
- PHASE 2 PART 2 (task-18): src/core/Updater.* 23:50, src/core/ShellIntegration.* 23:49,
  src/core/Settings.* 23:49, src/ui 00:01-00:02, src/main.cpp 23:54, SuperCopy.exe 00:08:29,
  test binary 00:09:42; section 11 uses its line numbers.
- PART 2 RECHECK (task-20): Updater 00:21-00:23, ShellIntegration 00:22, MainWindow 00:21-00:22,
  SettingsDialog 00:22, test_updater 00:22, SuperCopy.exe 00:25:46, test binary 00:27:00;
  section 11.6 re-checks PH2B-1/6/8/9.
The repository has no git metadata (git status: fatal: not a git repository), so no commit hash
can be cited; snapshots are identified by file mtimes and by the quoted symbols/functions.

Scope: src/core/Common.h, JobItem.h, PathUtils.*, MetadataHandler.*, ConflictResolver.*,
JobQueue.*, CopyEngine.*, StateMachineHarness.*, src/main.cpp, from UI Phase 1:
src/ui/MainWindow.*, src/ui/Renderer.*, src/resource.rc, src/app.manifest, and from Phase 2
Part 1: src/core/Settings.*, src/ui/TrayIcon.*, src/ui/SettingsDialog.*, src/app.ico, and from
Phase 2 Part 2: src/core/Updater.*, src/core/ShellIntegration.*, src/main.cpp, the Part 2 test
files. tests/ and CMakeLists.txt were read for context only.

Method: full read of every file above; builds/tests executed read-only; every finding below was
verified against the source text. No source file was modified by this audit.

Severity: P0 = data corruption, deadlock, crash, or UAF reachable in normal use.
P1 = data loss, silent wrong result, or hang/deadlock reachable through the public API.
P2 = defect or contract/spec gap with a limited trigger or bounded impact.

---

## 0. Evidence captured during the audit

1. P0-1 reproduced on the pre-fix binary (build\Release\supercopy_tests.exe, 20/10/2026
   20:36:05): running it with the filter "[CopyEngine]" did not exit and was killed after
   20 s (test process pid 15308). The first CopyEngine test calls engine.Wait() immediately
   after Start(), which is enough to deadlock the pre-fix engine.
2. First-pass final build (21:12:26): suite exits 0 in 0.71 s -> 29 test cases / 1510
   assertions; ctest 1/1 in 0.63 s. (The 21:09:27 build had one ScopedFindHandle test-side
   failure, fixed by the driver at 21:10:35.)
3. Second-pass snapshot (task-3 final, test binary 21:23:27): the suite exits 0 by itself in
   1.14 s -> "All tests passed (3410 assertions in 49 test cases)"; ctest 1/1 in 1.19 s.
4. Third-pass snapshot (task-5 final, test binary 21:38:24): the suite exits 0 by itself in
   1.95 s -> "All tests passed (4216 assertions in 57 test cases)"; ctest 1/1 in 1.90 s.
5. Fourth-pass snapshot (task-6 final, src/core 21:46:56, test binary 21:50:54): the suite exits
   0 by itself -> "All tests passed (4289 assertions in 64 test cases)" (direct cold run 2.91 s;
   ctest 1/1 CoreTests passed in 1.40 s, labels unit;core, TIMEOUT 60). An earlier attempt
   raced the driver's rebuild (Release binary being relinked) and hung; the settled binary
   passes.
6. Fifth-pass snapshot (task-7 final, src/core 21:55:37, test binary 22:00:45): the suite exits
   0 by itself -> "All tests passed (4312 assertions in 67 test cases)" (direct run 1.95 s;
   ctest 1/1 CoreTests passed in 1.64 s). Independently confirmed the P2-42 seam split with
   findstr: s_testFailWorkerCreationAfter is present in supercopy_core_test.lib and absent from
   the production supercopy_core.lib.
7. Sixth-pass snapshot (task-8 final, src/core 22:03:09, tests/CMake 22:03:57, test binary
   22:07:43): "All tests passed (4381 assertions in 70 test cases)" in 1.66-1.82 s on three
   consecutive unloaded runs; ctest 1/1 CoreTests passed (2.19 s in the same command sequence).
   FLAKE OBSERVED: my first run was executed while the driver's rebuild was running (heavy
   load) and failed the known timing-sensitive "Item Status Trace - Paused and resumed item"
   (tests/test_engine_states.cpp:591 -> :253, "3 == 5" item states, 4376 total assertions
   because of the early abort); ctest re-ran the same binary immediately afterwards and passed.
   This is the P2-32 residual (sleep-based pause trace), not a product defect - concrete
   evidence is recorded in section 8.9.
8. Seventh-pass snapshot (task-9, tests only, src/core unchanged 22:03:09, test binary
   22:15:51): 3 runs under 4 CPU-burner processes (killed afterwards, 0 alive) all passed
   identically -> "All tests passed (4396 assertions in 70 test cases)" in 3.32-5.19 s;
   ctest 1/1 CoreTests passed in 2.01-2.03 s. The sixth-pass flake did not reproduce under this
   heavier load after the worker-side pause barriers replaced the sequencing sleeps. No current
   temp leftovers (the two supercopy_test_* dirs in %TEMP% are legacy fixed-name directories
   from 20:36/21:04, predating the unique-TempDir rewrite). No source file was modified by
   this review.
9. UI Phase 1 snapshot (task-11): SuperCopy.exe 22:42:42, engine suite binary 22:43:17.
   Read-only runs: --selftest exited 0 three times; --selftest --copy-src/--copy-dst exited 0
   and produced a byte-identical 8 MiB file (SHA-256 equal); the engine suite still exits 0
   with "All tests passed (4396 assertions in 70 test cases)"; no SuperCopy.exe process was left
   behind. Findings and verdict in section 9.
10. UI Phase 1 re-check snapshot (task-13): SuperCopy.exe 23:05:18 (src/ui 22:50-23:01).
   Read-only runs: --selftest exited 0 three times; the negative test --selftest --fail-render
   exited 1 twice (renderer failure is detected and surfaced); --selftest --copy-src/--copy-dst
   exited 0 with a SHA-256-identical 8 MiB destination; the engine suite still exits 0 with
   "All tests passed (4396 assertions in 70 test cases)"; 0 leftover SuperCopy.exe processes.
   Re-check and remaining nits in section 9.4.
11. Phase 2 Part 1 snapshot (task-16): SuperCopy.exe 23:38:24, test binary 23:39:26.
   Read-only runs: engine+settings suite exits 0 with "All tests passed (4513 assertions in 81
   test cases)"; the settings-only filter exits 0 with 117 assertions in 11 cases; --selftest
   exited 0 twice; --selftest --fail-render exited 1; a --settings-dialog probe opened the real
   modal window ("SuperCopy Settings" title enumerated), closing it via WM_CLOSE returned to the
   main window, then closing the main window exited the process with code 0 and left 0 processes.
   No source file was modified by this review.
12. Phase 2 Part 2 snapshot (task-18): SuperCopy.exe 00:08:29, test binary 00:09:42.
   Read-only runs: the suite exits 0 with "All tests passed (4638 assertions in 98 test cases)";
   the [Updater], [ShellIntegration], [Tray] and [Settings] filters each exit 0; --selftest exits
   0 twice; --selftest --fail-render exits 1; HKCU shell probes: --install-shell wrote all 8 verb
   keys + the SendTo shortcut (commands quoted, copy + move, %1/%V), --uninstall-shell removed
   them cleanly and was idempotent, 0 leftover processes; CLI probes: a valid --sources file opens
   the real destination picker (class #32770), a missing path opens only the main window, and
   --sources with no paths is a no-op. No source file was modified by this review.
13. Part 2 re-check snapshot (task-20): SuperCopy.exe 00:25:46, test binary 00:27:00.
   Read-only runs: suite exits 0 with "All tests passed (4644 assertions in 99 test cases)"; the
   [Updater] filter exits 0 (includes the new cancellation test); --selftest exits 0 twice;
   --selftest --fail-render exits 1. Shell probe: --install-shell wrote 8/8 verbs + SendTo, all
   with MultiSelectModel=Player and quoted copy/move commands; --uninstall-shell removed our keys
   and the shortcut (idempotent) while leaving the non-empty *\shell parent (another app's verb)
   intact. CLI relative probe: --sources sample.txt (relative, from that directory) opened the
   destination picker. PH2B-9 focus automation was blocked by the session (AttachThreadInput
   returned false), so it is code-verified only; 0 leftover processes.

---

## 1. Summary (severity-sorted)

| ID | Sev | Status | Finding | Primary refs |
|----|-----|--------|---------|--------------|
| P0-1 | P0 | FIXED (verified) | Wait()/Pop() deadlock: workers never exit after the queue drains | JobQueue.cpp:30-60, CopyEngine.cpp:63-67,127-140 |
| P0-2 | P0 | FIXED (verified) | Data race on the non-atomic progress-throttle time_point | CopyEngine.cpp:755-777, CopyEngine.h:126-130 |
| P0-3 | P0 | FIXED (verified) | Pre-extended destination never truncated: zero-padded wrong content | CopyEngine.cpp:568-580 |
| P1-1 | P1 | FIXED | Small-file fast path deletes a pre-existing destination even when CopyFileEx failed before touching it | CopyEngine.cpp:374-405 |
| P1-2 | P1 | FIXED | Move ignores DeleteFileW failure and reports Done; source file silently remains | CopyEngine.cpp:628-640 |
| P1-3 | P1 | FIXED | Directory Move is copy-only: source directory tree is never moved or removed | CopyEngine.cpp:219-253 |
| P1-4 | P1 | FIXED | ScanDirectory follows reparse points: junction/symlink cycle = endless BFS / OOM | PathUtils.cpp:383-387 |
| P1-5 | P1 | FIXED (bounded-Wait residual P2-23) | Wait() is an unbounded blocking join with no timeout; UI-thread deadlock and hung-I/O hang | CopyEngine.cpp:111-140,290 |
| P2-1 | P2 | FIXED | Non-disk-full SetEndOfFile failure leaves file pointer at EOF; later truncation can persist zero-prefix content | CopyEngine.cpp:499-523,568-580 |
| P2-2 | P2 | STILL OPEN (documented only) | All callbacks may be invoked concurrently by N workers (and by the UI thread for force updates); contract undocumented | CopyEngine.cpp:234,262,290,798 |
| P2-3 | P2 | FIXED (safe-callback helpers) | Callback exception escapes a worker thread (std::terminate) and can leave the progress CAS stuck | CopyEngine.cpp:69-116,637-649,723-730,932-942,1589-1600 |
| P2-4 | P2 | FIXED | Callbacks fire during ~CopyEngine (after UI objects may already be gone) | CopyEngine.cpp:20-23,127-140 |
| P2-5 | P2 | PARTIAL | CopyEngine is not thread-safe for Start/Wait/~; self-detach in JoinWorkers can leave a detached worker using freed this | CopyEngine.cpp:25-36,111-125 |
| P2-6 | P2 | STILL OPEN | Rename-conflict resolution is check-then-use: two workers can pick the same " (N)" target | ConflictResolver.cpp:40-46, CopyEngine.cpp:279-313 |
| P2-7 | P2 | PARTIAL | Progress/count accounting on cancel/failure: bytes of deleted partials count, dropped items never terminal, no cancelled counter | CopyEngine.cpp:562-563,586-602, JobQueue.cpp:36-38 |
| P2-8 | P2 | STILL OPEN | No free-space pre-check; GetAvailableDiskSpace is dead code | PathUtils.cpp:161-187 |
| P2-9 | P2 | STILL OPEN | Destination-inside-source / self-copy guard is dead code; Start never enforces it | PathUtils.cpp:130-144, CopyEngine.cpp:25-82 |
| P2-10 | P2 | STILL OPEN | Directory creation failure ignored (dir marked Done); EnsureDirectoryExists returns true when a file owns the name | CopyEngine.cpp:238,247-248; PathUtils.cpp:213-230 |
| P2-11 | P2 | STILL OPEN | Directory timestamps/attributes are restored before children are written, so child creation clobbers them | CopyEngine.cpp:240-245 |
| P2-12 | P2 | STILL OPEN | Metadata/ACL preservation failures are invisible (all return values ignored; no log/summary channel) | CopyEngine.cpp:240-245,407-415,617-626 |
| P2-13 | P2 | PARTIAL | ItemState::Paused is never set; per-item pause state required by DESIGN 14 is unimplemented | JobItem.h:24-33 |
| P2-14 | P2 | FIXED | Invalid pause event (CreateEvent failure) turns the pause wait into a 100% CPU livelock | CopyEngine.cpp:15-18,529-535 |
| P2-15 | P2 | STILL OPEN | ConflictPolicy::Ask without a conflict callback silently Skips every conflict | ConflictResolver.cpp:73-87, CopyEngine.cpp:25-82 |
| P2-16 | P2 | STILL OPEN | JobQueue::Push/PushBatch accept items after Seal/Shutdown; Reopen() is dead code | JobQueue.cpp:11-17,62-89 |
| P2-17 | P2 | FIXED | Move fast path passes MOVEFILE_COPY_ALLOWED although the volume check passed | CopyEngine.cpp:321-323 |
| P2-18 | P2 | PARTIAL | Small-file success path trusts stale item.size (no final size check); no DESIGN 7.7 size verification | CopyEngine.cpp:417-421 |
| P2-19 | P2 | STILL OPEN | StateMachine global state is toggled by every worker; ConflictWait/Paused can be overwritten by another worker | CopyEngine.cpp:286-294, StateMachineHarness.cpp:16-57 |
| P2-20 | P2 | STILL OPEN | src/main.cpp is still a stub: ignores lpCmdLine (--sources/--move), no WM_CLOSE guard, silent startup failure | main.cpp:43-61 |
| P2-21 | P2 | FIXED | CTest test has no TIMEOUT property, so a future deadlock blocks CI instead of failing fast | CMakeLists.txt:88 |

Status legend: FIXED = verified fixed in the current (third-pass) code; PARTIAL = main defect
fixed but a residual remains; STILL OPEN = unchanged. Rows P2-22..P2-32 were the second-pass
findings (section 8.3); rows P2-33..P2-38 are the third-pass findings (section 8.6.2). Ref
numbers in the P2-22+ rows are third-pass (src/core 21:37:04) unless noted.

| ID | Sev | Status | Finding | Primary refs (third pass) |
|----|-----|--------|---------|---------------------------|
| P2-22 | P2 | FIXED | CancelSynchronousIo-aborted ReadFile/WriteFile is reported Failed, not Cancelled | CopyEngine.cpp:343-358,917-923,1040-1053 |
| P2-23 | P2 | FIXED (no per-I/O timeout) | Cancel sweep is one-shot: I/O started after it can still hang Wait()/~CopyEngine; no per-I/O timeouts | CopyEngine.cpp:215-239,266-282 |
| P2-24 | P2 | FIXED (crash leftovers documented) | Staging name is predictable/not unique across processes; leftovers after crash | CopyEngine.cpp:58-62,360-382 |
| P2-25 | P2 | FIXED (P2-25c deferred, see P2-35) | Staging replace regressions: needs directory create right + delete share; loses EFS/compression/attrs of existing dest | CopyEngine.cpp:786-802,828-840,861-863 |
| P2-26 | P2 | FIXED (residual P2-37) | Failed small-file copy still clears the pre-existing destination's read-only attribute | CopyEngine.cpp:769-773,811-815,820-823 |
| P2-27 | P2 | FIXED | Leaf-directory detection is O(n^2) in Start and misclassifies with partial item sets | CopyEngine.cpp:19-33,142-170,611-622 |
| P2-28 | P2 | FIXED | FinalizeDirectoryMoves ignores removal failures; can remove an empty source dir after a failed move | CopyEngine.cpp:535-577,624-640 |
| P2-29 | P2 | FIXED (Wait() still void) | Wait() from a worker callback silently no-ops; last-worker tail callback can recurse via forced progress | CopyEngine.cpp:241-264,300-307,459-463 |
| P2-30 | P2 | STILL OPEN (hang risk P2-33) | WaitFor can report true on a partially-created run / never-started engine | CopyEngine.cpp:181-187,309-341 |
| P2-31 | P2 | STILL OPEN | Reparse-point directories are now silently omitted (cloud/DFS/mount-point subtrees) | PathUtils.cpp:383-391 |
| P2-32 | P2 | FIXED (worker-side barriers; junction availability note) | New state/pause/cancel tests are timing-sensitive; junction test can silently skip | tests/test_engine_states.cpp:248-282,650-676; tests/test_copy_engine.cpp:18-50,203-235 |

| ID | Sev | Status | Finding | Primary refs (third pass) |
|----|-----|--------|---------|---------------------------|
| P2-33 | P2 | FIXED (residuals P2-39/P2-40) | Partial thread-creation failure poisons m_activeWorkers: engine unusable and Cancel()+Wait() can spin forever | CopyEngine.cpp:184-213,306-341 |
| P2-34 | P2 | FIXED (residual P2-41) | Cancel sweep can abort the last worker during directory finalize, mis-reporting directory Moves as Failed on a cancelled run | CopyEngine.cpp:254-261,556-575,636-691 |
| P2-35 | P2 | STILL OPEN (unchanged per lead) | P2-25 fallbacks are direct overwrites: a failed/cancelled fallback can leave a partially overwritten destination (all-or-nothing lost) | CopyEngine.cpp:909-925,952-977 |
| P2-36 | P2 | FIXED (undeletable partial reported) | Streaming partial-file cleanup still ignores DeleteFileW failures (prealloc/disk-full/loop/verify paths) | CopyEngine.cpp:443-466,1093-1117,1185-1212 |
| P2-37 | P2 | FIXED (truncated content residual) | Read-only bit can still be lost: streaming/Move clear it before a fallible operation; small-file failure skips restore on cancel | CopyEngine.cpp:827-848,934-939,1052-1077 |
| P2-38 | P2 | FIXED (no log channel; nit P2-43) | Checksum failure records errorCode 0; P2-25c extended-attribute limitation accepted; crash staging leftovers inert | CopyEngine.cpp:468-479,1201-1212 |

| ID | Sev | Status | Finding | Primary refs (fourth pass) |
|----|-----|--------|---------|---------------------------|
| P2-39 | P2 | FIXED (two-phase start gate) | RollbackFailedStart can leave real copy outputs and stale progress counters; a failed Start does not mean nothing happened | CopyEngine.cpp:191-233,328-389 |
| P2-40 | P2 | FIXED | RollbackFailedStart joins workers directly: a worker inside a blocking user callback (Ask) can deadlock Start() | CopyEngine.cpp:328-349,586-623 |
| P2-41 | P2 | FIXED (structural abortability; synthetic test) | P2-34 fix unregisters the cancel handle before finalize, so a hung RemoveDirectoryW can no longer be cancelled; Wait()/~CopyEngine can hang there | CopyEngine.cpp:309-326,625-655,710-766 |
| P2-42 | P2 | FIXED (test-only core lib) | Test-only worker-creation-failure seam is compiled into the production binary | CMakeLists.txt:43-53,89-97; CopyEngine.h:257-264 |
| P2-43 | P2 | FIXED | VerifyCopiedFile maps any checksum-computation failure (open/read error) to ERROR_CRC "mismatch" | CopyEngine.cpp:516-537,1335-1424 |

| ID | Sev | Status | Finding | Primary refs (fifth pass; P2-47 sixth) |
|----|-----|--------|---------|-------------------------------------|
| P2-44 | P2 | FIXED (restore invariants before notifying) | RollbackFailedStart is not exception-safe around item-status callbacks: a throwing callback leaves Start half-rolled (m_isRunning still true) and the engine unusable until destruction | CopyEngine.cpp:404-443 |
| P2-45 | P2 | FIXED (Copying only after pool complete) | A failed Start still publishes Queued->Copying before the pool is validated; state callbacks observe a run that never started, then Idle | CopyEngine.cpp:244-282 |
| P2-46 | P2 | FIXED (documented in comments) | P2-41 regression is synthetic (peer seeds m_completionPending); aborting a genuinely hung RemoveDirectoryW has no end-to-end test | CMakeLists.txt:43-46; tests/test_engine_states.cpp:1342-1344 |
| P2-47 | P2 | NEW (NIT) | Swallowed callback exceptions have no logging/diagnostic channel (ties P2-12); catch(...) also swallows std::bad_alloc and programming exceptions | CopyEngine.cpp:69-116 |

The three P0s are retained because they are the initial reason for this audit, came with
regression tests, and must not regress.

---

## 2. P0 findings (all fixed in the audited snapshot - verified by re-read)

### P0-1 - Wait()/Pop() deadlock: idle workers never exited, Wait() joined forever (FIXED)
Pre-fix behaviour: Start() pushed the batch once; JobQueue::Pop() waited on
(queue non-empty || shutdown || cancel) and never returned false after the last item, so every
worker blocked in Pop() forever. CopyEngine::Wait() then joined workers that would never exit
(the first CopyEngine test hung; see section 0). The "last worker" completion block was
unreachable in a normal run, so IsRunning() also stayed true after the work was done.
Fix in snapshot: JobQueue gained a "sealed / no more producers" flag (JobQueue.h:31-39,
JobQueue.cpp:30-60, m_sealed at JobQueue.h:62-63). Pop() returns false when the queue is empty
and sealed (JobQueue.cpp:44-47) or shut down (:40-42) or cancelled (:36-38). Start() does
Clear -> PushBatch -> Seal (CopyEngine.cpp:63-67) and waits for leftover workers with
JoinWorkers() first (CopyEngine.cpp:33-36); Wait() now JoinWorkers() (CopyEngine.cpp:111-140).
Regression test: tests/test_job_queue.cpp:33-50 and :52-65.
Verification: re-read loop/queue semantics (every exit path decrements m_activeWorkers once,
CopyEngine.cpp:205-216) and the final suite exits by itself with ctest green (section 0). Keep
the regression test and add a CTest timeout (P2-21) so a future regression fails CI instead of
hanging it.

### P0-2 - Data race on the progress-throttle timestamp (FIXED)
Pre-fix, TriggerProgressUpdate() read and wrote the non-atomic
std::chrono::steady_clock::time_point m_lastProgressReportTime from several worker threads
(the read happened before the m_isReportingProgress CAS), which is a C++ data race / UB and
could corrupt the time_point.
Fix in snapshot: the timestamp is now std::atomic<int64_t> nanoseconds
(CopyEngine.h:126-130, initialised and reset at CopyEngine.cpp:17 and :61) guarded by relaxed
load/store with the existing CAS gate (CopyEngine.cpp:762-777). The remaining concurrency
surface of the callbacks is covered by P2-2.

### P0-3 - Pre-extended destination was never truncated (FIXED)
Pre-fix, ExecuteStreamingCopy() extended the destination to item.size with SetEndOfFile and
never truncated it to the bytes actually written, so a stale/overstated item.size (source
shrunk, directory snapshot raced the copy, caller passed a wrong size) produced a zero-padded
file that was reported Done.
Fix in snapshot: after a successful copy loop the file is seeked and truncated to
item.bytesTransferred (CopyEngine.cpp:568-580), failure of that truncation fails the job.
Regression coverage: tests/test_copy_engine.cpp:292-318 (item claims 4 MiB, source is 64 KiB).
Residual edge: P2-1 (pre-allocation failure path) and P2-18 (small-file path still trusts
item.size).

---

## 3. P1 findings (ALL FIVE FIXED in task-3 - original descriptions below)

Status: P1-1, P1-2, P1-3, P1-4 and P1-5 are fixed in the task-3 snapshot; the verification
evidence and the residuals are in section 8.1. The text below is the first-pass defect record
with the 21:05:16 line numbers; use section 8 for current refs.

### P1-1 - Small-file fast path deletes a pre-existing destination when CopyFileEx fails
Refs: CopyEngine.cpp:337-342 (call), :366-405 (ExecuteSmallFileCopy), deletion at :389-391.
What is wrong: for an overwrite, the original destination file is untouched when CopyFileExW
fails before it opens/replaces the destination (locked source, source deleted after the scan,
access denied, ERROR_REQUEST_ABORTED etc.). The error branch unconditionally calls
DeleteFileW(dstExt), so the user's existing destination is destroyed and the item is reported
Failed. The repo's own "locked source" scenario (tests/test_copy_engine.cpp:259-290) never
creates a destination at all, so it does not cover this; with an existing destination this is
irreversible data loss.
Minimal fix: capture "bool destExisted = PathUtils::FileExists(item.destination)" before
CopyFileExW and call DeleteFileW only when the destination did not exist; otherwise leave the
old file (or, better, copy to a temp name and replace only on success). Add a test: existing
destination + exclusively locked source -> item Failed AND destination still present with
original bytes.

### P1-2 - Move ignores source-deletion failure and reports Done
Refs: CopyEngine.cpp:628-631 (cross-volume / MoveFileEx fallback path), done at :633-640.
What is wrong: the streaming path copies, then DeleteFileW(srcExt) is called with the return
value discarded; the same for the cross-volume Move case (small-file path is Copy-only). If
the delete fails (read-only source attribute, another process holding the file without
FILE_SHARE_DELETE, ACL/network error), the item is marked Done and m_completedFiles increases,
so the UI reports "moved" although the source file still exists - the source is not lost, but
the operation silently did not move anything and a later retry duplicates data.
Minimal fix: check DeleteFileW's result; on failure clear the read-only attribute and retry
once; if it still fails, set item.state = Failed, item.errorCode/errorMessage and do not count
the item as completed (or report a distinct "copied, delete failed" warning per DESIGN 16).
Add a test with a read-only source file on the streaming path.

### P1-3 - Directory Move is copy-only; the source directory tree is never moved or removed
Refs: CopyEngine.cpp:219-225 (dispatch), :227-253 (ProcessDirectoryItem), :321-335 (fast
path is only reached for files, :255+).
What is wrong: JobItem::isDirectory items only call EnsureDirectoryExists + metadata; there is
no MoveFileExW of the directory and no reverse-order RemoveDirectoryW of the source. Files are
moved one by one (copy+delete for cross-volume, rename for same-volume), so after a successful
folder Move the entire source directory skeleton (all directories, with attributes/timestamps)
still exists. That contradicts DESIGN 7.4 ("same volume: instant rename") and 20 ("same-volume
move is instant"), and a user who sees "Done" and deletes the source manually is fine, but a
user who expected the source gone (or scripts that rely on it) see stale data.
Minimal fix: for a moved directory tree, either (a) on the same volume, do a single
MoveFileExW of the top-level source directory onto the destination when the destination does
not exist, or (b) after all children have been processed, delete the source directories
child-first (track processed directory items and RemoveDirectoryW them at the end of the run,
in reverse BFS order). Add a test: source/tree with a file, JobKind::Move, directory items
included -> source directory must be gone, destination complete.

### P1-4 - ScanDirectory follows reparse points without any cycle guard
Refs: PathUtils.cpp:329-397 (BFS), directory enqueue at :383-387.
What is wrong: the only directory test is "dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY".
Junctions/symlinks that point at an ancestor (Windows ships such junctions, e.g. under
%USERPROFILE%\AppData, and OneDrive/cloud reparse points are common) are enqueued again and
again: the BFS never terminates, outItems grows without bound (OOM), and a subsequent copy
would duplicate content. DESIGN 15 explicitly calls out reparse points/placeholders.
Minimal fix: skip entries with FILE_ATTRIBUTE_REPARSE_POINT (at least for recursion; copy them
as data/link if needed), or track visited directory identities via
GetFileInformationByHandle (volume serial + file index) in a set and skip repeats. Add a test
that creates a directory junction cycle and asserts the scan terminates.
This function is the intended folder scanner for "Add Folder"; the engine itself receives a
pre-scanned vector and has no cycle protection of its own.

### P1-5 - Wait() is an unbounded blocking join: deadlock hazard for the UI thread and hung I/O
Refs: CopyEngine.cpp:111-125 (JoinWorkers), :127-140 (Wait), conflict callback invoked on the
worker at :290, network I/O at :531-566, destructor at :20-23.
What is wrong: Wait() blocks the calling thread until every worker exits; there is no timeout,
no cancellation of an in-flight synchronous ReadFile/WriteFile, and no rule about which thread
may call it.
(a) UI deadlock: the conflict Ask callback runs on a worker thread. If the UI thread calls
Wait() (a natural way to finish a copy, and the pattern used by every engine test) while a
worker is inside the Ask callback and that callback needs the UI thread (modal or synchronous
dialog), both wait for each other forever. DESIGN requires the UI never to hang.
(b) Hung I/O: a worker stuck in ReadFile on a dead SMB/cloud mount never returns, so Wait() and
~CopyEngine() hang forever; DESIGN 15 wants network timeouts and DESIGN 2 says "no hang".
Minimal fix: document and enforce a threading contract ("Wait() must only be called from a
thread that is not needed to service callbacks"; the UI should rely on progress/state
callbacks and PostMessage), add a bounded WaitFor(timeout) that returns a status, use
overlapped/async I/O or CancelSynchronousIo with per-operation timeouts for network paths, and
make the destructor perform a bounded cancel-then-join. Add a test that Cancel() during a
blocked pop/wait still returns, and a docs note for the UI layer.

---

## 4. P2 findings (first-pass descriptions; current status in the section 1 table)

Status: several of these are fixed or partially fixed in the task-3 snapshot (section 8.4), and
eleven new second-pass defects continue as P2-22..P2-32 (section 8.3).

### P2-1 - Pre-allocation failure can leave a zero prefix and "success"
Refs: CopyEngine.cpp:499-523 (pre-extend), :568-580 (final truncate).
If SetFilePointerEx succeeds but SetEndOfFile fails with anything other than ERROR_DISK_FULL
(quota errors, SMB/FS quirks, ERROR_INVALID_PARAMETER on odd targets), the code neither fails
the job nor rewinds: the file pointer stays at item.size, the loop writes the payload after a
hole, and the new final truncation to bytesTransferred can persist a file that is
zero-prefixed garbage yet reported Done. Fix: on any pre-allocation failure (or if
SetFilePointerEx fails), seek back to offset 0 and continue without pre-allocation; alternatively
treat it as a job failure and delete the destination. Also check the pointer-reset
SetFilePointerEx return value.

### P2-2 - Callbacks may run concurrently on multiple workers
Refs: CopyEngine.cpp:229-233, :257-261 (copy under lock), :234-236, :262-264 (unlocked
invocation), :290, :792-800.
The engine copies each std::function under m_callbackMutex (so replacing a callback is safe),
but invokes the copies outside the lock on different worker threads; progress updates can also
come from the UI thread through the force=true calls in Start/Wait. Nothing documents this, and
the conflict callback in particular may be entered twice at once (two conflicting files), which
breaks a naive "one dialog / apply to all" UI. Fix: document "callbacks may be invoked
concurrently; marshal to the UI thread with PostMessage"; optionally serialize conflict
decisions with a dedicated mutex (no engine lock is held while invoking, so this cannot
deadlock) and/or add a non-reentrant conflict gate.

### P2-3 - User-callback exceptions terminate the process / break throttle state
Refs: CopyEngine.cpp:189-217 (worker loop), :773 (CAS acquire), :798-804 (callback + release).
An exception thrown by ProgressCallback/ItemStatusCallback/ConflictCallback propagates out of
the std::thread entry point, which calls std::terminate. If the progress callback throws after
m_isReportingProgress has been set true, the flag is never reset (line 802-804 is skipped), so
subsequent updates silently stop being reported. Fix: wrap user callbacks in try/catch (or
require noexcept in the contract) and reset m_isReportingProgress with an RAII guard.

### P2-4 - Callbacks fire during destruction
Refs: CopyEngine.cpp:20-23 (~CopyEngine -> Cancel -> Wait), :127-140 (state transition +
TriggerProgressUpdate(true)).
Wait() invokes the state-change callback and forces a progress callback. When the engine is a
member of a window/controller, its destructor may run after the UI objects the callback
captures have been destroyed (member destruction order), giving a latent use-after-free at
app shutdown. Fix: in ~CopyEngine, clear all callbacks (Set*Callback(nullptr)) before
Cancel()/Wait(), or guard callback invocation with a "destroying" flag.

### P2-5 - CopyEngine is not safe for concurrent Start/Wait/destruction
Refs: CopyEngine.cpp:25-36 (Start), :111-125 (JoinWorkers).
m_workers is iterated/joined/cleared without a mutex. Two Wait() calls (or Wait() racing
~CopyEngine/Start) perform a double join and concurrent vector access - undefined behaviour,
typically std::system_error/terminate. The "defensive" self-detach at JoinWorkers:117-121 is
worse than the problem it guards: it detaches an engine-owned thread that keeps using this
(m_activeWorkers, m_stateMachine, callbacks) after Wait() has returned; if the engine is then
destroyed, that thread runs on freed memory (UAF). Also, Start() silently returns false while
a cancelled run is still winding down (m_isRunning still true), with no status for the caller.
Fix: document a single-owner-thread contract (UI thread only) and enforce it, or protect
Start/Wait/JoinWorkers with a mutex and an atomic join-in-progress state; never detach - return
an error/assert instead. Consider Start() returning an enum reason (busy/invalid).

### P2-6 - Rename conflict resolution is check-then-use (TOCTOU)
Refs: ConflictResolver.cpp:40-46 (probe loop), CopyEngine.cpp:279-313 (FileExists then
CREATE_ALWAYS at :477-485).
GenerateRenamedPath only tests candidate existence; it does not reserve the name. Two workers
resolving conflicts for the same base name (e.g. merging two source folders that each contain
photo.jpg into one destination with policy Rename/Ask->Rename) can both choose "photo (1).jpg";
the second copy then either fails with a sharing violation (destination opened with share mode
0) or overwrites depending on timing. The FileExists -> CREATE_ALWAYS sequence has the same
TOCTOU shape for Overwrite. Fix: serialize conflict/rename decisions (dedicated mutex) and
atomically reserve the candidate with CreateFileW(..., CREATE_NEW, ...) - on
ERROR_FILE_EXISTS, increment and retry; keep the reserved handle or close it and reopen for
writing. Add a multi-worker rename-collision test.

### P2-7 - Progress and counters are inconsistent on cancel/failure
Refs: CopyEngine.cpp:562-563 (per-chunk completedBytes), :586-602 (deleted partial not
subtracted), JobQueue.cpp:36-38 (cancel drops queued items), CopyEngine.cpp:296-312
(failed/skipped not counted as completed), :205-216 (terminal state).
completedBytes includes bytes written to partial files that are then deleted; cancelled files
never increment completed/failed/skipped, so completedFiles can never reach totalFiles; items
still queued when Cancel() fires are dropped by Pop() and never receive an ItemStatusCallback
(Cancelled) - their rows stay Queued/Pending in the UI; there is no cancelled counter and no
per-item result list, so DESIGN 16's error summary cannot be produced. ETA/progress can stall
at 99% and mixed runs report Completed. Fix: account bytes per item and only commit
item.size/bytes on success (or subtract on cleanup), add a Cancelled counter and emit a final
ItemStatus callback for every queued item at cancel; keep
completed+failed+skipped+cancelled == totalFiles and expose per-item results.

### P2-8 - No destination free-space pre-check
Refs: PathUtils.cpp:161-187 (GetAvailableDiskSpace, never called); CopyEngine.cpp:499-523 and
:543-566 (only opportunistic ERROR_DISK_FULL handling); DESIGN 16 requires the pre-check.
Fix: in Start() (or the UI driver) sum item.size and compare with GetDiskFreeSpaceEx on the
destination volume; fail fast with a clear per-item reason or refuse Start. Reuse the existing
helper instead of dead code.

### P2-9 - Self-copy / destination-inside-source guard not enforced
Refs: PathUtils.cpp:130-144 (IsDestinationInsideSource, called only by
tests/test_path_utils.cpp:43-49); CopyEngine.cpp:25-82 (Start), :266-276 (per-file same-file
check only).
DESIGN 16 requires guarding against destination-inside-source and self-copy. The engine only
checks source==destination per file via IsSamePath; it never validates directory roots, so
copying C:\src to C:\src\backup (or Start with overlapping roots) silently produces nested
copies and, for Move, can leave partially-destroyed trees. Fix: validate every
(source root, destination root) pair in Start with IsSamePath/IsDestinationInsideSource and
reject (return false plus an error enum/message). Keep the per-file check.

### P2-10 - Directory creation failures are ignored and can be masked by a file
Refs: CopyEngine.cpp:238 (return value discarded), :247-248 (unconditional Done);
PathUtils.cpp:213-230 (:225-229 returns true on ERROR_ALREADY_EXISTS even if a file occupies
the name).
ProcessDirectoryItem reports Done even when EnsureDirectoryExists failed (access denied, path
too long on a bad target, disk full on the parent), so the UI shows a completed directory that
does not exist. EnsureDirectoryExists compounds this by returning true when CreateDirectoryW
fails with ERROR_ALREADY_EXISTS and the existing object is a regular file. Fix: check the
return value and set Failed + errorCode/errorMessage; in EnsureDirectoryExists, on
ERROR_ALREADY_EXISTS re-test DirectoryExists and return that result.

### P2-11 - Directory metadata is restored before children clobber it
Refs: CopyEngine.cpp:240-245 (directory timestamps/attributes), :615-626 (file metadata),
BFS order comes from PathUtils.cpp:329-397.
Directory items are processed before their children; creating a file inside a directory updates
that directory's last-write time, so the preserved directory timestamp is immediately lost.
Fix: defer directory metadata restoration to a post-pass after all children are processed
(e.g. collect directories and apply timestamps/attributes child-first at completion), or apply
directory metadata only when the directory has no children left.

### P2-12 - Metadata/ACL preservation failures are invisible
Refs: CopyEngine.cpp:240-245, :407-415, :617-626 (all return values ignored);
MetadataHandler.cpp:26-47, :97-103, :105-158.
CopyTimestamps/CopyAttributes/CopySecurityInfo are best-effort by design, but nothing records
or reports a failure (no log, no per-item warning, no count). For example with preserveOwner
enabled on an unelevated process the owner/group restore typically fails (SE_RESTORE_NAME), and
the user still believes it succeeded. Fix: at minimum aggregate a warning count/flag (and a log line) per item/run; design
the UI error summary around it (DESIGN 8/16).

### P2-13 - ItemState::Paused is never assigned
Refs: JobItem.h:24-33 (enum), CopyEngine.cpp pause loop :529-535 (no item state change).
DESIGN 14 requires per-item state (Pending/Queued/Copying/Paused/Done/Failed/Skipped); the
engine only changes the global state. Paused items keep showing Copying. Fix: in the pause wait
loop, transition the current item to Paused when it first blocks and back to Copying on resume,
emitting ItemStatusCallback (throttled) for both; or expose pause per item through
GetProgress/current item.

### P2-14 - Pause wait can livelock at 100% CPU
Refs: CopyEngine.cpp:15-18 (CreateEventW may return NULL), :529-535 (pause loop).
If CreateEventW fails (rare OOM), m_pauseEvent is invalid; WaitForSingleObject(NULL, 50)
returns WAIT_FAILED immediately, the inner while never exits (unless cancelled), and every
worker spins at 100% CPU forever, so the run and Wait() never complete. Fix: validate the event
in the constructor (fail Start or fall back to Sleep-based pause), and treat WAIT_FAILED as an
error, not a timeout.

### P2-15 - Ask policy without a conflict callback silently skips
Refs: ConflictResolver.cpp:73-87 (fallback), CopyEngine.cpp:25-82 (Start does not validate
the callback), :278-313.
If options.conflict == Ask and no ConflictCallback was registered, every conflict is silently
marked Skipped; the user sees a successful run with files missing. DESIGN 9 says the default is
Ask, which implies a prompt. Fix: reject Start (false + reason) when
conflict == Ask && !conflictCallback, or downgrade to Overwrite only with an explicit warning
callback/log; never silently skip.

### P2-16 - JobQueue accepts pushes after Seal/Shutdown; Reopen is unused
Refs: JobQueue.cpp:11-17 (Push/PushBatch do not inspect state), :62-69 (Reopen), :79-89
(Clear resets both flags).
Push after Seal leaves items that will never be popped (workers exit when the sealed queue is
empty) with no error; Reopen was added for reuse but CopyEngine uses Clear() instead, so the
API surface is confusing. Fix: return bool from Push/PushBatch and reject when sealed or shut
down (or assert), and either use Reopen in Start or delete it. Document that Clear() is the
only supported reuse primitive.

### P2-17 - MOVEFILE_COPY_ALLOWED on the "same volume" fast path
Refs: CopyEngine.cpp:321-323.
IsSameVolume was just checked, so COPY_ALLOWED is redundant; if the volume detection were ever
wrong (volume mount points/GUID paths), MoveFileEx would do an internal cross-volume copy with
no progress, no cancel, no retry and no verify, hiding a slow synchronous copy inside the
"instant rename" branch. Fix: drop MOVEFILE_COPY_ALLOWED; on failure fall back to the
instrumented streaming path (already the next code path).

### P2-18 - Small-file path trusts stale item.size; no final size verification
Refs: CopyEngine.cpp:417-421 (bytesTransferred/item.size), :425-426; DESIGN 7.7.
CopyFileEx copies the real content, but the engine adds the snapshot item.size to the counters
and never compares the resulting size with the source. With a stale size (source changed after
ScanDirectory) progress/ETA and the "always verify final size" requirement are both violated.
Fix: after a successful CopyFileExW, query the destination size (GetFileSizeEx) and use that;
compare source vs destination size and fail/warn on mismatch.

### P2-19 - Global state toggled by every worker
Refs: CopyEngine.cpp:286-294 (ConflictWait and restore), :84-100 (Pause/Resume),
StateMachineHarness.cpp:16-57.
With N > 1 workers, one worker leaving ConflictWait transitions the engine back to Copying (or
Paused) while another worker is still waiting for a conflict/skip answer; the same shape
applies to Pause/Resume and Failed/Completed terminal decisions. The UI therefore shows a
state that contradicts the workers. Fix: maintain atomic counters for "workers in conflict"
and "paused" and derive the displayed state from the counters (transition only on 0->1 and
1->0), rather than letting each worker drive the state machine.

### P2-20 - main.cpp is still a stub
Refs: main.cpp:43-61 (silent failure), :32-77 (wWinMain ignores lpCmdLine).
DESIGN 10 requires --sources/--move parsing for the Explorer context menu, and DESIGN 11
requires the close-while-running guard; neither exists. RegisterClassExW/CreateWindowExW
failures return 0 with no message. This is expected for the current phase, but acceptance
criterion 20 will fail until the shell is implemented. No memory/handle bug in the current
stub (the unused CopyEngine is destroyed safely).

### P2-21 - CTest timeout missing
Ref: CMakeLists.txt:88.
add_test(NAME CoreTests COMMAND supercopy_tests) has no TIMEOUT, so the deadlock class fixed
in P0-1 would hang CI for ctest's default 1500 s instead of failing fast.
Fix: set_tests_properties(CoreTests PROPERTIES TIMEOUT 60) (or the expected full-suite
duration x 3). Advisory only: CMakeLists.txt is outside this task's write scope.

---

## 5. Verified-clean (checked, no defect found)

These areas were examined with the same adversarial lens and are correct in the snapshot:

- Handle RAII: ScopedHandle/ScopedFindHandle move ctor/assignment, Reset, Release and IsValid
  are correct (no double close, moved-from is INVALID_HANDLE_VALUE, Reset closes the old
  handle). Common.h:19-132.
- ComPtr refcounting: copy AddRef, move transfers without AddRef, Reset=Release, Attach
  takes ownership, Detach releases ownership; no imbalance in the current code
  (Common.h:135-226; also covered by tests/test_raii_handles.cpp:140-166). Not yet used by
  production code.
- FormatMessageW allocation: FORMAT_MESSAGE_ALLOCATE_BUFFER result is copied into wstring and
  freed with LocalFree on the success path; zero-size failure path returns without freeing an
  unallocated buffer. Common.h:229-256.
- Security descriptor lifetime: GetNamedSecurityInfoW -> SetNamedSecurityInfoW -> LocalFree(pSD)
  in the correct order, with pDacl/pSidOwner pointers used while pSD is alive.
  MetadataHandler.cpp:131-158. (No leak found; the failure path is defensive-only.)
- BCrypt cleanup: algorithm provider and hash handles are closed on every return path in
  VerifyFileChecksum's lambda (CopyEngine.cpp:643-700).
- Lock ordering / callbacks under lock: StateMachineHarness copies the callback and invokes it
  after releasing m_mutex (StateMachineHarness.cpp:76-79); CopyEngine copies callbacks under
  m_callbackMutex and invokes them unlocked (CopyEngine.cpp:792-800); the state/speed/callback
  mutexes are never nested. No deadlock found from lock ordering itself.
- Queue correctness: the condition-variable predicate includes queue/shutdown/seal/cancel;
  notify_all/notify_one pairing has no lost-wakeup path; cancel is checked before popping and
  again before processing (JobQueue.cpp:30-52; CopyEngine.cpp:192-200).
- Large files: no 32-bit truncation found - chunk sizes are clamped <= 16 MiB and cast to DWORD
  safely (JobItem.h:84-86, CopyEngine.cpp:544), while sizes/offsets use uint64_t/LARGE_INTEGER.
- Zero-byte files: streaming path ends on first ReadFile(0), truncation to 0 is valid; the
  small-file path uses CopyFileEx. Both covered by tests.
- Read-only destination overwrite: ClearReadOnly is called before CREATE_ALWAYS / CopyFileEx
  (CopyEngine.cpp:310-312) and the result path is tested (tests/test_copy_engine.cpp:233-257).
- Same-file detection: normalized-case path comparison plus volume serial/file index for
  existing files (PathUtils.cpp:85-128); handles are RAII and share-read/write/delete.
- Partial-file cleanup on streaming cancel/failure: destination handle is closed before
  DeleteFileW (CopyEngine.cpp:583-588); the streaming error path does not delete a destination
  it never created (P1-1 is specific to the small-file path).
- Pause mechanism shape: manual-reset event (signaled=running), checked before each chunk,
  50 ms wake-up while paused, cancel wakes the wait - no busy loop while the event is valid
  (the invalid-event livelock is P2-14).
- State machine table: valid/invalid transitions match tests/test_state_machine.cpp and the
  engine resets the machine in Start() before a reuse run (CopyEngine.cpp:37).
- Destructor/reuse ordering in the snapshot: JoinWorkers before state reset and queue reuse,
  queue Clear resets shutdown+seal (JobQueue.cpp:79-89), which is what makes
  Start -> Cancel -> Start work (regression test tests/test_copy_engine.cpp:320-354).

---

## 6. Test and CI gaps (do not let these regress)

- No engine test uses directory items (isDirectory is never set in tests; grep count 0), so
  P1-3/P2-10/P2-11 are entirely untested.
- No test calls ScanDirectory at all, so P1-4 (reparse cycles) and the scan's relPath logic are
  untested.
- No test for a pre-existing destination + failing CopyFileEx (P1-1), nor for a failing source
  delete on Move (P1-2).
- No test for >4 GiB files, >MAX_PATH/UNC input to the engine, destination-inside-source at the
  engine level, cancel-while-paused, or two workers resolving the same rename target.
- Concurrent progress callbacks are exercised indirectly by the 4-worker test
  (tests/test_copy_engine.cpp:356-397), but no test asserts the callback threading contract
  (P2-2) or exercises concurrent conflict callbacks.
- CTest TIMEOUT/LABELS are now present (P2-21 fixed, CMakeLists.txt:88-94).
- Second-pass coverage added: state traces (tests/test_engine_states.cpp:197-400), item-status
  traces (:406-580), WaitFor (:586-622), P1-1/P1-2/P1-3 regressions (:628-739), exhaustive 9x9
  state table (tests/test_state_machine.cpp:87-187), real-junction scan cycle
  (tests/test_path_utils.cpp:115-141).
- Third-pass coverage added: P2-22..P2-29 regressions (tests/test_engine_states.cpp:786-1034),
  concurrent same-destination staging (:851-892), replace-fallback with no delete sharing
  (:894-932), read-only preservation (:934-971), partial directory Move (:973-1007), Wait from
  an item-status callback (:1009-1034); helpers ListStagingFiles (:104-121) and
  CreateFileWithPatternSeeded (:83-102).
- Fourth-pass coverage added: P2-33 partial/zero worker creation via the test seam
  (tests/test_engine_states.cpp:1068-1122), P2-34 cancelled directory finalize (:1124-1155),
  P2-36 cleanup-failure helper (:1157-1176), P2-37 failed Move attribute restore (:1178-1213),
  P2-38 checksum classification (:1215-1252); the seam is RAII-reset by WorkerCreationFailureScope
  (:36-46).
- Fifth-pass coverage added: two-phase gate rollback asserted with no destination file, all-zero
  progress, terminal Cancelled item and engine reuse (tests/test_engine_states.cpp:1077-1151); a
  3 s blocking Ask callback that must never run (P2-40, :1288-1322); deterministic peer-driven
  finalize classification (:1153-1185); WaitFor completion-phase observation (:1324-1336);
  verification I/O error classification (:1338-1356). The P2-34 timing caveat from the fourth
  pass is resolved (test is now deterministic); the seam split was independently checked with
  findstr (symbol only in supercopy_core_test.lib).
- Sixth-pass coverage added: throwing progress callback (tests/test_engine_states.cpp:
  1376-1398), throwing item-status callback during a failed Start + reuse (:1400-1439),
  throwing conflict callback -> Skip (:1441-1468); P2-45 is asserted by the P2-33 state trace
  (:1107-1112). CONCRETE FLAKE EVIDENCE: one loaded run failed "Item Status Trace - Paused and
  resumed item" (:591 -> :253, 3 != 5 states) while ctest re-ran and passed - the sleep-based
  pause trace is the remaining CI-determinism risk (P2-32); fix by waiting for the first
  progress chunk before Pause(), as the cancel test does.
- Seventh-pass coverage added (tests only): deterministic WorkerPauseBarrier
  (tests/test_engine_states.cpp:248-282; tests/test_copy_engine.cpp:18-50) plus
  TraceRecorder::WaitForItemState (:216-223) replace every sequencing sleep; 8 pause-based
  tests converted with exact traces retained (:500-535, :650-676, :678-722, :746-765,
  :888-960; tests/test_copy_engine.cpp:203-235). Sleep audit: only the two 1 ms atomic-
  observation backoffs (:319 / test_copy_engine.cpp:262) and the intentional 3 s P2-40
  callback (:1395) remain; the P2-32 flake class is eliminated and was verified under a
  4-CPU-burner load (3/3 green, 4396 assertions).
- Still missing after task-9: P2-25(a) staging-ACCESS_DENIED fallback (needs ACL setup), P2-30,
  P2-31 reparse subtrees, P2-35 fallback failure, P2-41 end-to-end abort of a genuinely hung
  RemoveDirectoryW (documented as structural, P2-46), P2-47 logging/diagnostics for swallowed
  callback exceptions (ties P2-12), the callback threading contract (P2-2), >4 GiB and
  >MAX_PATH/UNC at engine level. P2-32 is fixed except for the junction test's availability
  WARN if mklink /J is unavailable (not a timing flake).

---

## 7. Suggested fix order for task-3 (historical - completed)

Line numbers are pinned to the snapshot described at the top; after task-3 edits, re-anchor by
symbol/function name (the quoted snippets and function names remain stable).

1. P1-1 and P2-10 (same overwrite/directory error-handling area; smallest diff, prevents data
   loss).
2. P1-2 + P1-3 + P1-5 (Move/directory completion and Wait contract; coordinate with the UI
   layer because the Wait contract is a design decision).
3. P1-4 (scanner cycle guard; needs a junction test).
4. P2-7 and P2-18/P2-8 (progress/accounting and size/space verification; UI relies on these).
5. P2-2/P2-3/P2-4/P2-5 (threading contract, exception safety, destruction); then P2-6/P2-19.
6. Remaining P2s and the CMake timeout.

---

## 8. Second pass after task-3 (src/core snapshot 21:22:36, test binary 21:23:27)

NOTE: 8.1-8.5 record the task-3 second pass (historical). 8.6 is the task-5 third pass;
8.7 is the task-6 fourth pass; 8.8 is the task-7 fifth pass; 8.9 is the task-8 final
micro-round; 8.10 is the task-9 test-determinism round and supersedes the statuses/verdict in
8.4-8.9.

Method: re-read every file changed by task-3 (CopyEngine.h/.cpp - 193/1062 lines, JobQueue.h/.cpp,
PathUtils.cpp, CMakeLists.txt, all tests), re-anchored every reference by symbol/function, and ran
the shipped Release binary + ctest read-only (section 0 item 3). No source file was modified.

### 8.1 Verification of the five P1 fixes (all hold)

- P1-1 FIXED. ExecuteSmallFileCopy copies into a sibling staging file (CopyEngine.cpp:590) and
  replaces the destination only after CopyFileEx succeeded (:618-631); a failure deletes only the
  staging file (:602-604), so a pre-existing destination is untouched. Verified by code path and
  by tests/test_engine_states.cpp:628-660 (locked source, 8 KiB destination survives byte-for-byte,
  no staging file left). Residuals: P2-25, P2-26.
- P1-2 FIXED. The cross-volume / MoveFileEx-fallback path checks DeleteFileW(source), clears a
  read-only source attribute and retries once, and reports Failed with the destination kept
  (CopyEngine.cpp:860-888). Test tests/test_engine_states.cpp:662-689 holds the source without
  FILE_SHARE_DELETE and asserts Failed + source and destination both present.
- P1-3 FIXED. Leaf directory Move uses a same-volume MoveFileExW rename (CopyEngine.cpp:448-461);
  tree Moves record their source directories (:463-466) and FinalizeDirectoryMoves removes them
  bottom-up after the last worker finishes (:394-418). Tests :691-708 (leaf rename, source gone)
  and :710-739 (tree move, source tree gone). Residuals: P2-27, P2-28.
- P1-4 FIXED. ScanDirectory skips directories carrying FILE_ATTRIBUTE_REPARSE_POINT and does not
  enqueue them (PathUtils.cpp:383-391); file reparse points are still copied as data (:396-403).
  Test creates a real junction cycle and asserts exactly one payload item
  (tests/test_path_utils.cpp:115-141). Residual: P2-31.
- P1-5 FIXED as bounded-wait semantics, NOT as a hard cancel guarantee. WaitFor() waits on a
  completion condition variable for a bounded time and commits the terminal state on success
  (CopyEngine.cpp:221-232; threading contract documented at CopyEngine.h:47-59). Cancel() aborts
  in-flight synchronous I/O with CancelSynchronousIo on duplicated worker thread handles
  (:159-178, :281-292). JoinWorkers no longer detaches and skips self-joins (:180-196). Tests
  :586-622 (WaitFor success, timeout while paused, cancel unblocks). Residuals: P2-22, P2-23,
  P2-29, P2-30; per-operation network timeouts are still not implemented and ~CopyEngine() still
  calls the unbounded Wait().

### 8.2 Answers to the specific second-pass concerns

- FinalizeDirectoryMoves double execution: SAFE. The worker tail (:312) and Wait() (:207) both call
  it, but both swap m_moveSourceDirs under m_dirMoveMutex (:394-399), so the second caller sees an
  empty vector. Wait() joins all workers first (:199), so the last worker's finalize and any
  RemoveDirectoryW complete before Wait() finalizes. No push can happen after m_activeWorkers
  reaches 1 (:309-312). Directory-removal failure handling is a separate residual (P2-28).
- CancelSynchronousIo handle lifetime/races: SAFE for use-after-free/double-close. A worker
  DuplicateHandle()s its own thread (:285-292) and pushes the handle under m_workerHandlesMutex;
  it erases the handle under the same mutex before CloseHandle (:324-332). Cancel() iterates the
  vector under that mutex (:163-172); Start() joins leftover workers (:52) before clearing the
  vector (:63-66). Residuals: one-shot sweep race and DuplicateHandle failure (P2-23); a
  push_back bad_alloc would leak the duplicated handle (very low risk nit).
- Staging collision/leftovers: RISK CONFIRMED (P2-24). The staging path is destination +
  ".supercopy_tmp_" + item.id (:590) - predictable and not unique across processes or engine
  instances (ids are caller-supplied and usually restart at 1). Two concurrent copies to the same
  destination can collide, and a crash leaves the staging file behind because nothing sweeps it;
  the DeleteFileW results on the failure paths are ignored (:604, :620). Behavioural regressions:
  P2-25.
- Unsynchronized ItemState writes: NO new engine-internal data race found. Each worker mutates
  only its own popped JobItem copy, queue members are disjoint, MarkQueuedItemsCancelled drains
  only what remains after the workers exit (:420-427), and m_leafDirectoryIds is written only in
  Start before the threads start (:67, :92-114). Remaining exposure is the callback contract
  (P2-2): callbacks may be invoked concurrently and NotifyItemStatus passes a short-lived
  const JobItem& (:342-351), so a callback must copy synchronously; the new tests do this
  correctly (tests/test_engine_states.cpp:121-154). Aggregate accounting from P2-7 still remains:
  per-item Cancelled is delivered, but CopyProgress has no cancelled counter, so totals never
  reconcile.
- Wait() from a worker callback: NOT permanently stuck in Copying. JoinWorkers returns without
  joining when it finds the calling thread in m_workers (:183-188), and Wait() then bails out
  when m_activeWorkers != 0 (:200-204), so the run continues and the last worker still commits
  the terminal state (:309-322). However the no-op is silent (the caller cannot detect it), and
  from the last worker's own tail callback m_activeWorkers is already 0, so Wait() proceeds and
  its TriggerProgressUpdate(true) (:218) can re-enter the same progress callback (P2-29).

### 8.3 New defects introduced or exposed by the task-3 fixes

P2-22 - CancelSynchronousIo-aborted I/O is reported as Failed, not Cancelled.
Refs: CopyEngine.cpp:159-178 (Cancel), :760-788 (chunk loop), :815-833 (failure branch),
:686-693 (source-open failure). Cancel() aborts the worker's in-flight ReadFile/WriteFile, which
returns FALSE with ERROR_OPERATION_ABORTED (995). The loop only sets cancelled=true when the
top-of-loop cancel check at :765 sees the flag first, so an aborted I/O falls into the generic
failure branch: item.state = Failed, errorCode = 995, m_failedFiles++ - for a user-requested
cancel. This also makes the item-cancel trace test racy (tests/test_engine_states.cpp:486-511 can
observe Failed instead of Cancelled when the cancel lands inside a blocking call).
Fix: in the ReadFile/WriteFile failure handling and after the source-open retries, treat
m_cancelRequested || transferError == ERROR_OPERATION_ABORTED as cancelled=true.

P2-23 - P1-5 residual: the cancel sweep is one-shot and can be missed; no per-I/O timeouts.
Refs: CopyEngine.cpp:159-178, :760-788, :198-219, :281-292. The check at :765 and the blocking
ReadFile/WriteFile/CreateFile at :772/:784/:667 are not atomic with the sweep at :163-172 (and
Cancel() returns immediately after the first call because of the exchange guard at :160). I/O
started after the sweep is never cancelled, so a worker blocked on a dead SMB/cloud mount can
still make Wait()/~CopyEngine() hang forever; WaitFor() only bounds the caller, not the worker.
A DuplicateHandle failure (:285-292) silently disables cancellation for that worker. Fix: sweep
periodically until workers exit (e.g. inside WaitFor/Wait), or gate "about to issue synchronous
I/O" under the handle mutex, or use overlapped I/O with timeouts (DESIGN 15).

P2-24 - Staging name is predictable/not unique; leftovers are not cleaned up.
Ref: CopyEngine.cpp:590 (:604, :620 for deletes). The staging path is
destination + ".supercopy_tmp_" + item.id, so two processes/engine instances copying the same
destination (ids usually collide, e.g. 1) use the same staging file: one open can fail with a
sharing violation (spurious Failed) or both can write before the final rename wins. A crash (or a
failed DeleteFileW) leaves a dangling ".supercopy_tmp_" file in the user's destination directory,
and Start() never cleans stale staging files. Fix: embed GetCurrentProcessId() plus an
engine-unique GUID/counter in the name; sweep stale siblings of planned destinations in Start()
(only ones matching our pattern) or document the leftovers.

P2-25 - Staging replace introduced overwrite regressions.
Refs: CopyEngine.cpp:581-631, :524-525, :633-641. (a) Staging requires create-file permission in
the destination directory; overwriting an existing file where the user has file-level write but no
directory create right now fails, while a direct overwrite used to work. (b) MoveFileEx
(REPLACE_EXISTING) needs delete sharing on the existing destination: a destination opened by
another process with FILE_SHARE_WRITE but without FILE_SHARE_DELETE now fails, where the old
CopyFileEx overwrite could succeed. (c) Replacing via rename drops destination-only attributes
(EFS encryption, compression, sparse/pinned state) because CopyAttributes restores only the
source mask. Fix: on staging-create failure with ERROR_ACCESS_DENIED and an existing destination,
fall back to the direct overwrite path; document/accept attribute loss or copy the extended
attributes deliberately.

P2-26 - Failed small-file copy still clears the destination's read-only attribute.
Refs: CopyEngine.cpp:524-525 (ClearReadOnly before path selection), :602-616 (failure branch).
The P1-1 fix preserves the destination bytes, but ClearReadOnly(item.destination) is still called
before the staging attempt, so a failed overwrite leaves the user's pre-existing destination with
its read-only bit cleared. Fix: clear the read-only bit only immediately before the final
MoveFileEx replace, or restore attributes on failure.

P2-27 - Leaf-directory detection is O(n^2) and misclassifies partial item sets.
Refs: CopyEngine.cpp:89-114 (Start), :448-461 (fast path). For every directory item Start scans
every item and does a prefix compare (via _wcsnicmp), so n items cost O(n^2) on the owner thread
(100k items is ~1e10 comparisons and a visible UI stall). The leaf test also only sees the
caller-supplied list: a partial list makes a non-leaf directory "leaf" and MoveFileEx then moves
files that were not part of the job. Raw source strings are compared without normalization.
Fix: build an unordered_set of normalized sources and walk ancestors; require a complete item
list (or an explicit option) before enabling the rename fast path.

P2-28 - FinalizeDirectoryMoves residuals.
Refs: CopyEngine.cpp:394-418, :463-466, :468-479. RemoveDirectoryW failures are ignored (source
directories silently remain). Source directories are recorded and removed for every Move
directory item even when its EnsureDirectoryExists/copy failed (P2-10 is still open), so an empty
source directory can be deleted after a failed "move" while the item is reported Done; the
P1-3 tests only cover single-worker success paths. Fix: record a source directory only after a
successful directory create/copy; set Failed + error when removal fails; add failure-path tests.

P2-29 - Wait() from a worker callback is a silent no-op; tail re-entrance can recurse.
Refs: CopyEngine.cpp:180-196 (JoinWorkers), :198-219 (Wait), :309-322 (tail). JoinWorkers cannot
tell "self found" (early return, no join) from a completed join, so Wait() returns silently when
called mid-run from a callback (state not committed; the last worker later commits, so this is
not a permanent stuck state). From the last worker's tail callback m_activeWorkers is already 0,
so Wait() proceeds and TriggerProgressUpdate(true) (:218) re-enters the same progress callback.
Fix: make JoinWorkers return bool (joinedAll) and have Wait/WaitFor return early when false; skip
forced progress when called re-entrantly.

P2-30 - WaitFor edge cases.
Refs: CopyEngine.cpp:221-232, :125-131. If thread creation partially fails (Start stores
m_activeWorkers then emplace_back throws), m_activeWorkers never returns to 0: WaitFor blocks for
the whole timeout, then Wait() (:198-204) bails out early, yet WaitFor returns true. WaitFor also
returns true on a never-started engine. Fix: track the actually-created worker count (or a
join-set) atomically, catch std::system_error in Start and roll m_activeWorkers/m_isRunning back,
and return a not-started/failed status for never-started engines.

P2-31 - Reparse-point directories are now silently omitted.
Refs: PathUtils.cpp:383-391, :396-403. The P1-4 blanket skip prevents cycles but also drops
cloud (OneDrive/Dropbox Smart Sync), DFS and mount-point directory subtrees from the scan with no
item, warning or log; DESIGN 15 explicitly expects placeholders to hydrate. Fix: cycle detection
by directory identity (volume serial + file index) instead of an unconditional skip, or expose a
warning callback/log for skipped links.

P2-32 - New tests are timing-sensitive / can silently skip.
Refs: tests/test_engine_states.cpp:486-511 (cancel vs CancelSynchronousIo-abort race, P2-22),
:513-537 (8 MiB pause trace), :539-580 (queued-cancel assumes Pause() wins against a 1 MiB
copy), :369-400 (pause trace), tests/test_path_utils.cpp:128-131 (junction test WARNs and returns
if mklink is unavailable, silently removing the P1-4 coverage). Fix: drive the assertions from
deterministic barriers (pause/cancel only after observing a chunk boundary through the progress
callback) and make the junction test either a hard requirement or an explicit SKIP with a visible
message.

### 8.4 P2 status after task-3

Fixed: P2-1 (prealloc rewind, CopyEngine.cpp:716-752), P2-4 (destructor clears callbacks,
:20-34), P2-14 (event validation :43-47 and WAIT_FAILED sleep :371-389), P2-17 (no
MOVEFILE_COPY_ALLOWED :539), P2-21 (CTest TIMEOUT/LABELS, CMakeLists.txt:88-94).
Partial: P2-5 (no detach :180-196 and the contract is documented at CopyEngine.h:47-59, but
concurrent Start/Wait is still UB), P2-7 (bytes rolled back :818-820/:838-840 and queued items get
terminal Cancelled status :420-427, but CopyProgress still has no cancelled counter), P2-13
(streaming items only, :353-392; directory and small-file phases are not pause-aware), P2-18
(real destination size used :643-650, but no source-vs-destination size comparison, so DESIGN 7.7
"always verify size" is still not done).
Still open unchanged: P2-2 (documented only, CopyEngine.h:47-59), P2-3, P2-6, P2-8, P2-9,
P2-10, P2-11, P2-12, P2-15 (Start :36-135 still accepts Ask without a conflict callback), P2-16,
P2-19, P2-20.
New: P2-22..P2-32 OPEN.

### 8.5 Verdict

GO-WITH-NITS. The five P1 fixes hold, no new P0/P1 defect was found, and the suite is green
(49 cases / 3410 assertions in 1.14 s; ctest 1.19 s, binary exits by itself). Before UI
integration, fix the three highest-value new nits: P2-22 (user cancel misclassified as Failed and
the item-cancel trace test made racy), P2-23 (the P1-5 hang window remains for I/O started after
the one-shot cancel sweep; ~CopyEngine is still unbounded), and P2-24/P2-25 (staging collisions,
leftovers, overwrite behaviour regressions). Then P2-27 (Start O(n^2) stall) and P2-28
(directory-removal failure handling). The pre-existing P2-2/P2-3/P2-10/P2-11/P2-12/P2-19 are
unchanged and still need a decision before the UI layer depends on them.

---

### 8.6 Third pass after task-5 (src/core snapshot 21:37:04, test binary 21:38:24)

Method: re-read CopyEngine.h/.cpp (227/1278 lines), the unchanged JobQueue/PathUtils, the new
tests, re-anchored every reference by function name; ran the shipped Release binary + ctest
read-only (section 0 item 4). No source file was modified.

#### 8.6.1 Verification of the P2-22..P2-29 fixes (all hold)

- P2-22 FIXED. ClassifyFailure() (CopyEngine.cpp:343-358) maps a pending Cancel or
  ERROR_OPERATION_ABORTED to ItemState::Cancelled without incrementing failedFiles, and is used
  on every file failure path: source open :917-923, destination open :942-947, pre-allocation
  :960-977, chunk read/write :1040-1053, checksum :1056-1065, Move source delete :1097-1103.
  Tests: the item-cancel trace :527-552 and the paused-cancel regression :786-808 both assert
  the last item state is Cancelled; the paused-cancel test also asserts failedFiles==0.
- P2-23 FIXED. Cancel() always sweeps (it no longer early-returns before AbortInFlightIO,
  :215-230/:232-239); Wait()/WaitFor() use JoinWorkersWithCancelSweep(), which re-sweeps
  CancelSynchronousIo and waits on the completion CV every 50 ms while workers are alive
  (:266-282; Wait :300-307; WaitFor :309-341). Tests: repeated Cancel + WaitFor :810-831,
  blocking Wait after cancel :833-849. Residual: no per-operation I/O timeout (driver
  acknowledged); a worker blocked in a non-cancellable wait (e.g. a user conflict callback)
  still makes Wait() unbounded.
- P2-24 FIXED. MakeStagingPath() appends process id + a process-wide atomic counter (:58-62);
  RemoveStagingFile() retries after clearing read-only and returns success/failure (:360-382);
  failures are appended to item.errorMessage (:804-817, :842-853, :855-859); test with two
  engines copying to one destination :851-892. Residual: a crashed process can still leave an
  inert staging file (documented :53-55) and nothing sweeps it.
- P2-25 FIXED except the deferred item. Staging ACCESS_DENIED + existing destination falls back
  to the historical direct overwrite (:786-802); a replace failing with
  SHARING_VIOLATION/ACCESS_DENIED falls back to a direct overwrite from the completed staging
  file when the destination existed (:828-840); test :894-932. P2-25(c) extended attributes
  (EFS/compression/sparse) remain a known limitation, documented at :861-863 and deferred.
  New residual risk: P2-35.
- P2-26 FIXED for the small-file path. The old destination's attributes are captured before the
  attempt (:769-773), restored when the attempt fails without cancel (:811-815), and the
  read-only bit is cleared only immediately before the successful replace (:820-823); test
  :934-971 asserts the bit survives a failed copy. Residuals in the other paths: P2-37.
- P2-27 FIXED. Start() now does an O(n * path-depth) canonical ancestor walk
  (CanonicalPathKey :19-33, :142-170) instead of the pairwise prefix scan; the rename fast path
  additionally requires IsDirectoryEmpty(source) (:37-51, :611-622) so partial item lists cannot
  move unlisted files. Covered by :973-1007.
- P2-28 FIXED. A directory Move item is recorded only after EnsureDirectoryExists(destination)
  succeeded (:624-640); FinalizeDirectoryMoves() checks RemoveDirectoryW and re-reports a
  remaining source directory as Failed (completed--, failed++, item.errorMessage) instead of
  leaving a silent Done (:535-577); covered by :973-1007.
- P2-29 FIXED. IsWorkerThread() (:241-249) + JoinWorkers() returning bool (:251-264) let Wait()
  return early only when it cannot join (:300-307) and WaitFor() return false when called from a
  worker (:309-312); the worker tail calls CommitCompletion() (:459-463), and a callback that
  re-enters Wait() from that tail is now a no-op instead of recursion; test :1009-1034.
  Residual nit: Wait() returns void, so the worker-callback no-op is still silent (the contract
  is documented at CopyEngine.h:47-60 and WaitFor() is the detectable variant).

#### 8.6.2 New/residual findings from the third pass (P2-33..P2-38)

P2-33 - Partial thread-creation failure poisons m_activeWorkers (P2-30 is still open and now
worse). Refs: CopyEngine.cpp:181-187, :266-282, :300-307. Start() stores m_activeWorkers =
workerCount (:182) and then emplaces threads (:185-187); if emplace_back throws (thread/handle
limits, OOM) the exception escapes Start with m_isRunning still true and m_activeWorkers counting
threads that were never created. The created workers decrement, but the count can never reach 0:
Start() returns false forever and, after Cancel(), JoinWorkersWithCancelSweep() loops
"while (m_activeWorkers > 0) sweep + wait 50 ms" forever, so Cancel()+Wait()/~CopyEngine() hang.
This is a rare trigger but it converts the previous P2-30 no-op into a hang. Fix: wrap the
emplace loop in try/catch (or create all threads first), decrement m_activeWorkers for each
failure, set m_isRunning=false and return false on failure; alternatively derive completion from
a created-worker counter.

P2-34 - Cancel sweep can abort the last worker during directory finalize.
Refs: CopyEngine.cpp:232-239 (AbortInFlightIO), :284-298 (CommitCompletion order),
:535-577 (FinalizeDirectoryMoves). While a cancel is pending, Wait()/WaitFor() keep sweeping
CancelSynchronousIo until m_activeWorkers reaches 0. The last worker sets m_activeWorkers to 0 at
:459 and then runs CommitCompletion() -> FinalizeDirectoryMoves(), whose RemoveDirectoryW calls
can issue synchronous I/O. An owner-side sweep that already passed its "> 0" check can land
inside that window and abort the removal; FinalizeDirectoryMoves then treats
ERROR_OPERATION_ABORTED as a real failure (not FILE_NOT_FOUND), decrements completedFiles,
increments failedFiles and re-states the directory item as Failed - on a run the user cancelled.
Local runs are unlikely to hit it, network shares are more exposed. Fix: stop aborting once the
worker enters the completion phase (e.g. a completion-phase flag), and/or treat
ERROR_OPERATION_ABORTED/ERROR_CANCELLED in FinalizeDirectoryMoves as cancelled (no
completed--/failed++).

P2-35 - P2-25 fallbacks lose the all-or-nothing guarantee.
Refs: CopyEngine.cpp:786-802 (staging ACCESS_DENIED -> direct overwrite of the destination),
:828-853 (replace denied -> direct overwrite from staging). Both fallbacks write the destination
in place. If the direct copy then fails part-way or is cancelled, a pre-existing destination is
left truncated/partially overwritten; the code restores attributes (:811-815/:848-850) but not
content, and on cancel it does not restore attributes at all. This is the exact class of data
loss P1-1 removed, reintroduced only in the rare fallback cases (and documented as a trade-off in
the code comment). Fix: keep a backup of the old destination (rename to a temp name) before the
direct fallback and restore it on failure, or refuse the fallback when a destination existed and
surface a clear error; at minimum mark the destination as potentially damaged in
item.errorMessage.

P2-36 - Streaming partial-file cleanup still ignores DeleteFileW failures.
Refs: CopyEngine.cpp:960-965 (preallocation disk-full), :971-977 (rewind failure),
:1040-1046 (chunk failure/cancel), :1056-1060 (checksum failure). The staging path deliberately
never ignores a failed delete (P2-24), but the streaming path still calls DeleteFileW(dstExt)
without checking: a locked/read-only partial destination can survive while the item is reported
Failed/Cancelled, and nothing tells the user. Fix: reuse RemoveStagingFile()/a checked helper for
the streaming cleanup and append the staging-style warning to item.errorMessage when it fails.

P2-37 - Read-only attribute can still be lost on failed operations outside the small-file path.
Refs: CopyEngine.cpp:711-715 (Move fast rename clears read-only before MoveFileEx, which can
still fail), :925-929 (streaming clears read-only before CreateFileW, which can fail e.g. with a
sharing violation), :811-815 (small-file failure restore is skipped when cancel is pending).
The P2-26 fix covers the common small-file failure, but these paths can still drop the
pre-existing destination's read-only bit even though the operation failed. Fix: re-apply the
captured attributes on every failure return, and do not special-case cancel.

P2-38 - Minor accepted/documented nits (no action required before UI work).
(a) A checksum failure passes ERROR_SUCCESS as the error code to ClassifyFailure
(CopyEngine.cpp:1061), so item.errorCode is 0 although the item is Failed; pass a real code
(e.g. ERROR_CRC) if the UI formats errorCode. (b) P2-25(c) extended-attribute loss is a documented
limitation (:861-863). (c) Crash-leftover staging files are inert but never swept (:53-55); a
future cleanup pass could remove *.supercopy_tmp_* siblings it owns.

#### 8.6.3 Updated P2 status (supersedes 8.4 for P2-22..P2-32)

FIXED: P2-22, P2-23 (no per-I/O timeout), P2-24 (crash leftovers documented), P2-25 (P2-25c
deferred, P2-35 residual), P2-26 (small-file path; P2-37 residual), P2-27, P2-28, P2-29 (Wait()
still void).
PARTIAL: P2-32 (P2-22/P2-23 hardened; junction test still WARNs; pause traces still sleep-based).
STILL OPEN: P2-30 (now a hang risk via P2-33), P2-31.
NEW: P2-33..P2-38 OPEN (8.6.2).
Unchanged from earlier passes: P2-2, P2-3, P2-5 (concurrent Start/Wait UB), P2-6, P2-8, P2-9,
P2-10, P2-11, P2-12, P2-13 (partial), P2-15, P2-16, P2-18 (partial), P2-19, P2-20.

#### 8.6.4 Updated verdict and top remaining risks

GO-WITH-NITS. The five P1 fixes and the eight second-pass nits (P2-22..P2-29) hold; the suite is
green (57 cases / 4216 assertions in 1.95 s, ctest 1.90 s, binary exits by itself) and no new
P0/P1 defect was found. The remaining items are P2-level: most are rare or clearly documented,
but P2-33 should be fixed before shipping because an OOM at Start() otherwise leaves the engine
permanently unusable and can hang Cancel()+Wait().
Top remaining risks, in order: P2-33 (thread-creation failure -> unusable/hanging engine),
P2-34 (cancel sweep vs directory-finalize race on network shares), P2-35 (fallback direct
overwrite can damage a pre-existing destination), then P2-36/P2-37 (partial-file cleanup and
read-only residual), then the unchanged P2-2/P2-3/P2-10/P2-11/P2-12/P2-19 for UI integration.

---

### 8.7 Fourth pass after task-6 (src/core snapshot 21:46:56, test binary 21:50:54)

Method: re-read CopyEngine.h/.cpp (248/1425 lines) and the new/changed tests; re-anchored every
reference by function name; ran the settled Release binary + ctest (section 0 item 5). One early
run raced the driver's relink and hung; the rebuilt binary passes, so that was not a product issue.

#### 8.7.1 Verification of P2-33/34/36/37/38 (fixed; P2-35 unchanged per lead)

- P2-33 FIXED. Start() checks the injection seam and wraps each emplace_back in try/catch
  (CopyEngine.cpp:192-204); on failure RollbackFailedStart() (:306-341) sets cancel, signals the
  pause event, shuts the queue, sweeps, joins the created workers, resets m_activeWorkers to 0,
  clears the duplicated handles and pending directory moves, and restores Idle/reusable
  flags/queue/state. Tests :1068-1122 cover one-worker and zero-worker creation failure, engine
  reuse, and Cancel()+WaitFor() no longer spinning. Residuals: P2-39/P2-40. The seam itself
  (private static atomic s_testFailWorkerCreationAfter, header :240-245; definition :12-13;
  checked at :193) is always -1 in production and RAII-reset in tests (:36-46); see P2-42.
- P2-34 FIXED. Each worker unregisters and closes its cancel handle before decrementing
  m_activeWorkers/CommitCompletion (:556-575), so a Wait/WaitFor sweep cannot abort the finalize
  phase; FinalizeDirectoryMoves() classifies a pending cancel or ERROR_OPERATION_ABORTED as a
  cancelled Move (completed--, no failed++) instead of a failure (:666-678). Test :1124-1155.
  Residual: P2-41 (finalize can now hang un-cancellable).
- P2-36 FIXED. RemovePartialDestination() (:443-466; read-only retry, false on failure) is used in
  all four streaming cleanup paths - preallocation disk-full :1093, rewind failure :1109,
  loop/cancel failure :1185, checksum failure :1205 - and a false result is appended to
  item.errorMessage. Peer test :1157-1176. Residual: an undeletable partial remains on disk and is
  only reported (no rollback is possible).
- P2-37 FIXED. The small-file failure path restores the old destination attributes unconditionally,
  including on cancel (:934-939); the Move fast path captures and restores them when MoveFileEx
  fails (:826-850); the streaming path captures attributes before ClearReadOnly and restores them
  if the destination open fails (:1049-1078). Test :1178-1213. Residual: a mid-copy streaming
  failure cannot restore already-truncated content (documented).
- P2-38 FIXED. VerifyCopiedFile() (:468-479) records ERROR_CRC on a mismatch and
  ERROR_OPERATION_ABORTED/Cancelled when a cancel is pending instead of errorCode 0; the streaming
  verify path uses it (:1201-1212). Tests :1215-1252. Residual: no log channel (P2-12) and the
  classification nit P2-43.
- P2-35 remains OPEN by lead decision (fallback direct-overwrite trade-off): code unchanged at
  :909-925 and :952-977, documented known limitation :985-987.

#### 8.7.2 New/residual findings (P2-39..P2-43)

P2-39 - RollbackFailedStart can leave real outputs and stale counters. Refs: CopyEngine.cpp:177-213
(the queue is sealed and the created workers start processing while Start is still creating the
rest of the pool), :306-341 (rollback only cancels/joins/clears the queue; it does not undo
completed destination files, does not emit terminal statuses for the drained queue, and does not
reset m_totalFiles/m_completedFiles/m_failedFiles/m_completedBytes), :343-357. Consequence: Start()
returning false does not mean "no file was touched" - a worker may already have copied items and
fired item-status/progress callbacks before the creation failure was noticed, and GetProgress()
afterwards reports a partial run while GetState() is Idle. Fix: a two-phase start gate (workers
block until Start publishes "all created"; on failure the gate tells them to exit before popping),
reset the progress counters in rollback, and emit Cancelled for the drained queue.

P2-40 - RollbackFailedStart's join can deadlock on a blocking user callback. Refs:
CopyEngine.cpp:306-341 (direct join after a single AbortInFlightIO sweep), :528-554 (a worker may
be inside ProcessItem), :783-811 (the Ask conflict callback runs on the worker). If the user's Ask
callback blocks waiting for the owner/UI thread - which is the thread currently executing
Start/Rollback - the join never returns and Start() deadlocks. The trigger needs a thread-creation
failure while a worker is already inside a blocking callback (rare), but the same two-phase start
gate that fixes P2-39 removes it completely; otherwise document that Ask callbacks must not block
the Start thread.

P2-41 - The P2-34 fix removes cancellation coverage from the finalize phase. Refs:
CopyEngine.cpp:556-575 (handle unregistered before completion), :636-691 (RemoveDirectoryW on
source directories), :288-304 (sweeps only registered handles). A RemoveDirectoryW that blocks on
a dead SMB/cloud share or an antivirus hold can no longer be aborted by Cancel(), so
Wait()/~CopyEngine() can hang in the last phase of a cancelled directory Move - the P1-5 hang
class narrowed to directory finalize. Fix options: keep the handle registered but mark a
"completion phase" that excludes chunk I/O from sweeping while still allowing a bounded abort of
finalize I/O, or make finalize non-blocking/timeout-aware; at minimum document the residual.

P2-42 (NIT) - The worker-creation-failure seam is compiled into the production binary. Refs:
CopyEngine.h:240-245 (private static atomic + friend struct CopyEngineTestPeer), CopyEngine.cpp:
12-13 (definition, -1), :192-197 (checked in Start). It cannot be set from outside the friend, but
it is still an injection point in release builds and a permanent header/ABI surface. Recommendation:
guard it with a build define defined only for the test target, or accept and document it as an
intentional seam.

P2-43 (NIT) - VerifyCopiedFile maps every verification failure to ERROR_CRC. Refs:
CopyEngine.cpp:468-479, :1261-1318 (VerifyFileChecksum returns false for open/read failures as
well as true hash mismatches). An antivirus lock or network drop during verification is reported as
"checksum mismatch", hiding the real cause from the error summary. Fix: return a status or
propagate GetLastError from VerifyFileChecksum and use ERROR_CRC only for a genuine hash difference.

#### 8.7.3 Updated status (supersedes 8.6.3 for P2-33..P2-38)

FIXED: P2-33 (residuals P2-39/P2-40), P2-34 (residual P2-41), P2-36 (undeletable partial
reported), P2-37 (truncated-content residual), P2-38 (no log channel, nit P2-43).
STILL OPEN: P2-30, P2-31, P2-35 (lead decision), P2-32 (PARTIAL: junction WARN; the P2-34
regression is timing-dependent).
NEW: P2-39, P2-40, P2-41 OPEN; P2-42, P2-43 are nits.
Unchanged earlier items: P2-2, P2-3, P2-5, P2-6, P2-8, P2-9, P2-10, P2-11, P2-12, P2-13 (partial),
P2-15, P2-16, P2-18 (partial), P2-19, P2-20.

#### 8.7.4 Verdict

GO-WITH-NITS. Suite green: 64 test cases / 4289 assertions, ctest 1/1 CoreTests passed in 1.40 s
(binary exits by itself). P2-33/34/36/37/38 are fixed and verified; no new P0/P1 defect was found.
The highest remaining risk is the rollback pair P2-39/P2-40 (a failed Start can leave copied
files/stale counters and, in a rare callback case, deadlock Start) - both are removed cleanly by a
two-phase worker start gate; then P2-41 (finalize can hang without cancellation).
P2-30/P2-31/P2-32/P2-35 and the long-standing P2-2/P2-3/P2-10/P2-11/P2-12/P2-19 remain for the
UI-integration phase. P2-35 is intentionally unchanged.

---

### 8.8 Fifth pass after task-7 (src/core snapshot 21:55:37, test binary 22:00:45)

Method: re-read CopyEngine.h/.cpp (267/1531 lines), CMakeLists.txt and the new tests; re-anchored
by function name; ran the settled Release binary + ctest read-only (section 0 item 6), and
independently checked the P2-42 seam split with findstr on the two static libraries. No source
file was modified.

#### 8.8.1 Verification of P2-39/40/41/42/43 (all fixed)

- P2-39 FIXED. Two-phase start gate: m_startGateEvent is a manual-reset event created closed in
  the constructor (CopyEngine.cpp:70-76) plus the m_startGateOpen atomic (CopyEngine.h:197-202).
  Start() closes the gate before creating anything (:191-193), every worker waits at the gate
  before its first Pop() (:599-606), and Start() publishes the pool only after the whole thread
  vector exists and the queue is sealed (:228-233). RollbackFailedStart opens the gate in abort
  mode, joins workers that never touched the queue/counters/callbacks, drains the queued items
  with terminal Cancelled statuses and resets every counter/flag/handle to a clean Idle engine
  (:328-389). Tests :1077-1151 assert: Start false, no destination file, all-zero GetProgress,
  only Cancelled item states, Cancel+WaitFor does not spin, and the engine is reusable.
- P2-40 FIXED. Same mechanism: RollbackFailedStart cannot hit a worker inside a blocking user
  callback because no worker has passed the closed gate (:328-349). The regression test
  :1288-1322 registers an Ask callback that would sleep 3 s, injects a creation failure, and
  asserts the callback is never entered and Start returns in <2 s.
- P2-41 FIXED (structural). A worker increments m_completionPending before m_activeWorkers can
  reach zero (:625-628) and decrements it after CommitCompletion (:634); the duplicated
  CancelSynchronousIo handle is unregistered/closed only after that (:636-649). Both
  JoinWorkersWithCancelSweep and WaitFor include the completion counter in their predicate
  (:309-326, :416-441), so the cancel sweep keeps running through FinalizeDirectoryMoves and an
  aborted RemoveDirectoryW is still classified Cancelled (completed--, no failed++) (:740-752).
  Peer test :1324-1336 verifies WaitFor treats the completion phase as unfinished. Residual:
  abortability is structural - there is no local way to genuinely hang RemoveDirectoryW, so no
  end-to-end test (P2-46).
- P2-42 FIXED. CMake now builds production supercopy_core without the define and a separate
  supercopy_core_test with SUPERCOPY_TEST_HOOKS; the test executable compiles with the same
  define and links the test library, while SuperCopy.exe links the production library
  (CMakeLists.txt:43-53,89-97). The seam declaration and definition are #ifdef-guarded
  (CopyEngine.h:257-264, CopyEngine.cpp:12-15). Independently verified with findstr:
  s_testFailWorkerCreationAfter is present in supercopy_core_test.lib and absent from
  supercopy_core.lib. Cost: the core is compiled twice (build time), accepted.
- P2-43 FIXED. VerifyFileChecksum(src, dst, DWORD& errorCode) returns the real Win32 error for
  open/read/hash failures and ERROR_CRC only for a genuine hash difference
  (CopyEngine.cpp:1335-1424). VerifyCopiedFile maps pending cancel -> ERROR_OPERATION_ABORTED/
  Cancelled, an I/O failure -> its own error/Failed, and a mismatch -> ERROR_CRC/Failed, with
  differentiated messages (:516-537). Test :1338-1356 (missing destination ->
  ERROR_FILE_NOT_FOUND, explicitly not ERROR_CRC).
- P2-34 regression is now deterministic: the test pushes a pending directory Move through the
  peer, sets a pending cancel and calls FinalizeDirectoryMoves directly (tests :1153-1185), so
  the classification branch is always exercised (the fourth-pass timing caveat is resolved).

#### 8.8.2 Fifth-pass nits (P2-44..P2-46)

P2-44 - RollbackFailedStart is not exception-safe around item-status callbacks. Refs:
CopyEngine.cpp:352-389. The rollback drains the queue and calls NotifyItemStatus(Cancelled) on
the Start thread (:352-360) before it restores m_isRunning/cancel/state (:384-388). If a user
item-status callback throws (P2-3 class), the exception escapes RollbackFailedStart and Start
after the workers were joined but before the flags are restored, leaving the engine unusable:
Start() will keep returning false because m_isRunning is still true, while the pool is gone.
Fix: restore the engine flags/state before notifying, or wrap the notification loop in
try/catch; the same hardening applies to any user callback invoked by Start.

P2-45 - A failed Start still publishes Queued->Copying before the pool is validated. Refs:
CopyEngine.cpp:191-233, :388. Start() transitions the state machine (:195-196) before creating
the workers; on a creation failure RollbackFailedStart later calls m_stateMachine.Reset() to
Idle (:388). State-change callbacks therefore observe a run that never started (Copying) and an
item-Cancelled burst while the state still says Copying. Cosmetic, but the UI log/trace is
misleading. Fix: transition to Queued before creation, Copying only after the gate is published
(:228+), and reset on the failure path.

P2-46 - Coverage nits for P2-41/P2-42. The P2-41 regression is synthetic: the peer sets
m_completionPending directly and checks WaitFor timeouts (tests/test_engine_states.cpp:
1324-1336); the actual abort of a genuinely hung RemoveDirectoryW remains structural-only
(acknowledged by the driver). The P2-42 split doubles core compile time (CMakeLists.txt:45) -
accepted, but worth noting for CI timing.

#### 8.8.3 Updated status (supersedes 8.7.3 for P2-39..P2-43)

FIXED: P2-39, P2-40, P2-41 (structural abortability), P2-42, P2-43.
STILL OPEN: P2-30, P2-31, P2-35 (lead decision), P2-32 (PARTIAL: junction WARN; pause traces
sleep-based; the fourth-pass P2-34 timing caveat is resolved).
NEW: P2-44, P2-45, P2-46 - all nits.
Unchanged earlier items: P2-2, P2-3, P2-5, P2-6, P2-8, P2-9, P2-10, P2-11, P2-12, P2-13 (partial),
P2-15, P2-16, P2-18 (partial), P2-19, P2-20.

#### 8.8.4 Verdict

GO-WITH-NITS. Suite green: 67 test cases / 4312 assertions in 1.95 s (ctest 1/1 CoreTests passed
in 1.64 s; binary exits by itself). P2-39/40/41/42/43 are fixed and verified; no new P0/P1
defect was found. The remaining items are nits or long-standing gaps: P2-44 (rollback
exception-safety if a user callback throws), P2-45 (cosmetic state trace on a failed Start),
P2-46 (coverage), then P2-30/P2-31/P2-32/P2-35 and the unchanged UI-integration set
(P2-2/P2-3/P2-10/P2-11/P2-12/P2-19). The core hardening series is at a good stopping point;
next meaningful work is the UI layer and the P2-8/P2-9/P2-15/P2-16 functional gaps.

---

### 8.9 Final micro-round after task-8 (src/core 22:03:09, tests/CMake 22:03:57, test binary 22:07:43)

Method: read CopyEngine.cpp (1603 lines) - the safe-callback layer and every invocation site, the
new Start ordering, RollbackFailedStart and the new tests; ran the suite four times and ctest.
No source file was modified.

#### 8.9.1 Verification of P2-3/P2-44/P2-45/P2-46

- P2-3 FIXED (root cause). One exception-safe invocation layer now sits between the engine and
  every user callback: SafeInvokeProgress / SafeInvokeItemStatus / SafeInvokeConflict /
  SafeInvokeStateChange (CopyEngine.cpp:69-116). It is used on every path: NotifyItemStatus
  (:723-730, also the rollback drain :440-443 and MarkQueuedItemsCancelled), TriggerProgressUpdate
  (:1589-1600, with the m_isReportingProgress reset still reachable after a throw), the conflict
  wrapper (:932-942 - a throw resolves to Skip, never Overwrite, and the destination is
  untouched), and SetStateChangeCallback (:637-649, which stores one exception-safe wrapper in
  the state machine). Public signatures are unchanged. Tests: throwing progress callback
  (tests/test_engine_states.cpp:1376-1398, run completes), throwing item-status callback during a
  failed Start (:1400-1439, engine reusable), throwing conflict callback (:1441-1468, item
  Skipped). Residual: P2-47.
- P2-44 FIXED. RollbackFailedStart restores counters, speed samples, duplicated handles, pending
  directory moves and the Idle flags/state BEFORE draining and notifying the queued items
  (:404-432, then :434-443); the notifications use the safe helper, so a throwing callback cannot
  leave Start unwinding with m_isRunning still true. Test :1400-1439.
- P2-45 FIXED. Start publishes Queued before creating the pool (:244-246) and Copying only once
  the whole pool exists, immediately before opening the start gate (:278-282); a launch failure
  goes Queued -> Idle through rollback's Reset (:432). The P2-33 test now records transitions and
  asserts that a failed Start never emits Copying (:1107-1112).
- P2-46 FIXED as documentation: synthetic-test note at tests/test_engine_states.cpp:1342-1344 and
  the core-built-twice note at CMakeLists.txt:43-46.

#### 8.9.2 Test-determinism evidence (P2-32)

Three consecutive unloaded runs passed: "All tests passed (4381 assertions in 70 test cases)" in
1.66-1.82 s; ctest 1/1 CoreTests passed (2.19 s in the same command sequence). One run that was
executed concurrently with the driver's rebuild (heavy CPU/disk load) failed the known
timing-sensitive "Item Status Trace - Paused and resumed item" (tests/test_engine_states.cpp:591
-> :253: actual 3 vs expected 5 item states, 4376 total assertions due to the early abort). The
immediately following ctest re-ran the same binary and passed. The pause trace calls Pause()
right after Start() while the worker can finish an 8 MiB copy first; it is the outstanding P2-32
sleep-based race, not a product defect. Deterministic fix: wait for the first progress chunk
(WaitForSomeProgress / completedBytes > 0) before Pause(), as the cancel test already does.

#### 8.9.3 Updated status (supersedes 8.8.3)

FIXED: P2-3 (root cause), P2-44, P2-45, P2-46 (documented).
NEW: P2-47 - nit: swallowed callback exceptions have no logging/diagnostic channel (ties into
P2-12) and catch(...) also swallows std::bad_alloc/programming exceptions.
STILL OPEN: P2-2 (documented concurrency contract), P2-5 (partial), P2-6, P2-8, P2-9, P2-10,
P2-11, P2-12, P2-13 (partial), P2-15, P2-16, P2-18 (partial), P2-19, P2-20, P2-30, P2-31,
P2-32 (partial - flake evidence above), P2-35 (lead decision).
Documented residuals: P2-25(c) extended attributes, P2-41 structural abortability, P2-46 double
core build.

#### 8.9.4 Final verdict

GO-WITH-NITS (hardening complete). The callback-exception class (P2-3) and the last
rollback/state-ordering nits are fixed and verified; the suite is green (70 cases / 4381
assertions in 1.66-1.82 s unloaded; ctest 1/1). No open P0/P1 correctness defect and no open
engine-correctness P2 defect was found by this audit. The remaining items are product/UI gaps
(P2-6/8/9/10/11/12/15/16/19/20), documented design choices (P2-2/P2-25c/P2-35/P2-41), test
robustness (P2-32 - the one observed flake) and the diagnostic-channel nit P2-47. Recommended
next steps: make the pause trace deterministic for CI, then start the UI layer and the
functional gaps; engine hardening can stop here.

---

### 8.10 Seventh pass after task-9 (tests only; src/core unchanged 22:03:09, test binary 22:15:51)

Method: read the new barrier helpers and every converted test, audited the remaining sleeps and
thread hand-offs, and ran the suite under a synthetic CPU load plus ctest (section 0 item 8).
No engine source changed in this round - only tests.

#### 8.10.1 Verification of the P2-32 fix (worker-side barriers)

- New WorkerPauseBarrier (tests/test_engine_states.cpp:248-282; mirrored in
  tests/test_copy_engine.cpp:18-50): it installs a progress callback that, on the first report
  with completedBytes > 0, calls engine.Pause() FROM THE WORKER THREAD and then signals a
  condition variable; the test thread waits on that barrier, then on
  TraceRecorder::WaitForItemState(Paused) (:216-223) before Resume()/Cancel(). Because the pause
  lands on the thread that is actively streaming, a descheduled test thread can no longer let the
  copy finish first - the sixth-pass race is structurally removed, not hidden behind looser
  assertions.
- Converted tests (exact traces retained): "Engine State Trace - Pause and Resume" (:500-535),
  "Item Status Trace - Paused and resumed item" (:650-676), queued-items-cancelled (:678-722),
  WaitFor-paused (:746-765), P2-22 (:888-916), P2-23 repeated-Cancel/blocking-Wait (:918-960),
  and tests/test_copy_engine.cpp "Pause and Resume" (:203-235, which now asserts
  GetState() == Paused exactly).
- Safety review: invoking Pause() from inside a progress callback is safe here -
  TriggerProgressUpdate copies the callback under m_callbackMutex, releases it, and invokes the
  callback via SafeInvokeProgress (CopyEngine.cpp:1589-1600); Pause() only touches the pause
  event, atomics and the (exception-safe) state machine. The barrier is declared after the engine
  and lives until Wait()/Cancel() has joined the workers, so the callback can never outlive it.
- Sleep audit: three sleeps remain in tests/ - two 1 ms polling backoffs that observe atomics
  (tests/test_engine_states.cpp:319, tests/test_copy_engine.cpp:262) and the intentional 3 s
  simulated blocking callback in P2-40 (:1395) that the start gate provably never enters. No
  sequencing sleep remains.

#### 8.10.2 Verification evidence

- Driver proof: 70 cases / 4396 assertions, 5 consecutive clean runs (1506-1851 ms) and 3 runs
  under load (1899-2918 ms), all EXIT=0 with identical counts; ctest 1/1 2.20 s; --order rand
  green; no temp leftovers.
- My independent run: rebuilt binary 22:15:51; 3 runs under 4 CPU-burner PowerShell processes
  (killed afterwards, verified 0 alive) -> exit=0, "All tests passed (4396 assertions in 70 test
  cases)" in 3.32/4.67/5.19 s; ctest 1/1 CoreTests passed in 2.01-2.03 s. The sixth-pass flake had
  reproduced under lighter load; it did not reproduce under this heavier load after the barrier
  conversion. src/core is unchanged since 22:03:09 (tests only).
- Temp hygiene: the only %TEMP% entries matching supercopy_test_* are two legacy fixed-name
  directories from 20:36/21:04, created before the unique-TempDir rewrite; the current suite
  leaves none.

#### 8.10.3 Updated status (supersedes 8.9.3)

FIXED: P2-32 (timing; worker-side barriers + sleep audit). Residual: the junction test still
WARNs and returns if mklink /J is unavailable (environment availability, not flake) - noted only.
NEW: none.
STILL OPEN: P2-2 (documented concurrency contract), P2-5 (partial), P2-6, P2-8, P2-9, P2-10,
P2-11, P2-12, P2-13 (partial), P2-15, P2-16, P2-18 (partial), P2-19, P2-20, P2-30, P2-31,
P2-35 (lead decision); P2-47 nit; documented residuals P2-25(c), P2-41 structural, core double
build. All reviewer-round hardening P2s (P2-3, P2-22..P2-29, P2-33..P2-34, P2-36..P2-47) are
fixed or documented.

#### 8.10.4 Final verdict (supersedes 8.9.4)

GO. Engine hardening is complete: the last test-determinism risk (P2-32) is eliminated with
worker-side barriers and verified under CPU load; the suite is stable and green (70 cases / 4396
assertions; ctest ~2.0-2.2 s; --order rand green; no leftover temp dirs). No open P0/P1 and no
open engine-correctness P2 defect remains. What is left is product/UI scope, not hardening: the
UI layer plus P2-6/P2-8/P2-9/P2-10/P2-11/P2-12/P2-13/P2-15/P2-16/P2-18/P2-19/P2-20, the
documented design choices (P2-2 contract, P2-25(c) extended attributes, P2-35 fallback trade-off
by lead decision, P2-41 structural abortability), the diagnostic nit P2-47 and the
UI/scanner-adjacent gaps P2-30/P2-31. Recommend freezing the engine core here and starting UI
integration.

---

## 9. UI Phase 1 audit (task-11)

Scope: src/main.cpp (rewritten), src/ui/MainWindow.h/.cpp (163/1730 lines),
src/ui/Renderer.h/.cpp (231/539 lines), src/resource.rc, src/app.manifest, and the CMake changes
(RC + /MANIFEST:NO). Engine public API unchanged. Method: full read of every new file, every
worker->UI and UI->engine hand-off traced, and read-only runs of the shipped binary
(section 0 item 9). Evidence: --selftest x3 exit 0; --selftest --copy-src/--copy-dst exit 0 with
a SHA-256-identical 8 MiB destination; engine suite still 70 cases / 4396 assertions green.

### 9.1 Findings (severity-sorted)

Status column: updated by the task-13 focused re-check (section 9.4); refs are post-task-12
line numbers. The original task-11 text after the table is the v1 defect record.

| ID | Sev | Status after task-12 | Title | Primary refs (v1) / re-check refs (9.4) |
|----|-----|----------------------|-------|--------------------------------------|
| UI-1 | P1 | FIXED (leak-on-timeout accepted, N5) | Engine can outlive the UI state/sync members it calls back into on a timed-out shutdown (UAF/hang) | MainWindow.h:216-218; MainWindow.cpp:424-453,793-810,1953-2018 |
| UI-2 | P2 | FIXED (residual N2) | A lost terminal-state PostMessage leaves the UI stuck in "running" forever | MainWindow.cpp:1180-1232,1953-2018 |
| UI-3 | P2 | FIXED | Snapshots carry no run generation: stale progress/item data can be applied to the next run | MainWindow.h:185-203; MainWindow.cpp:1099-1165,1738-1761 |
| UI-4 | P2 | FIXED | Renderer failures can be reported as success (S_FALSE), giving a silently blank window and a false-positive selftest | Renderer.cpp:198-236,277-327; MainWindow.cpp:827-837 |
| UI-5 | P2 | FIXED (residual N4) | --selftest rigor gaps: synthetic recreate, size-only copy check, quit ignored, single cycle, no DPI exercise | MainWindow.cpp:466-572; main.cpp:37-39,72-75 |
| UI-6 | P2 | FIXED (residual N3) | m_lastError is sticky and RESIZE RECREATE_TARGET is treated as fatal | Renderer.cpp:100-105,314-327 |
| UI-7 | P2 | FIXED | Partial text-format creation is cached forever, silently dropping all text while Draw reports success | Renderer.cpp:142-196,238-275 |
| UI-8 | P2 | FIXED | Hit-test row math disagrees with the renderer's +1 DIP row inset (off-by-one at row boundaries) | Renderer.h:103-120; Renderer.cpp:357,371; MainWindow.cpp:1396-1402 |
| UI-9 | P2 | FIXED | Per-item snapshot handling is O(entries x ids); large trees can freeze the UI during a copy | MainWindow.h:165-167; MainWindow.cpp:1496-1530,1516-1526 |
| UI-10 | P2 | FIXED (residual N1) | Synchronous scan on Start and a non-pumping 10 s WaitFor on close block the UI thread | MainWindow.cpp:579-637,793-810,902-924 |
| UI-11 | P2 | PARTIAL (tray, settings, shell menu, SendTo, --sources/--move and update check landed; updater download/apply and the Ask prompt remain deferred) | Phase-1 deferrals vs DESIGN (tray/settings/shell/updater/Ask; no --sources parsing) | main.cpp:34-75; MainWindow.cpp:1270-1353; section 11 |
| UI-12 | P2 | FIXED | AddPaths duplicate detection is O(n^2) with a NormalizePath syscall per dropped item | MainWindow.h:160; MainWindow.cpp:1556-1620 |
| UI-13 | P2 | OPEN (out of this re-check scope) | Per-entry aggregate state and per-file progress are coarse (no live per-item byte progress) | MainWindow.cpp:1473-1494,2034-2051 |
| UI-14 | P2 | FIXED | 14 D2D brushes are created/destroyed every frame; device-independent text formats are released on device loss | Renderer.cpp:127-133,238-275,314-318 |
| UI-15 | P2 | FIXED | No exception guard in WndProc/OnPaint: a bad_alloc can skip EndPaint/EndDraw and unwind through dispatch | MainWindow.cpp:55-65,639-661,813-850; Renderer.cpp:296-327 |

**UI-1 (P1) - Engine teardown vs UI member destruction order.** m_engine is declared
(MainWindow.h:124) before the snapshot mutex and other UI state (e.g. m_snapshotMutex at :147,
m_pendingProgress/items/state, m_progress...). Members are destroyed in reverse declaration order,
so m_snapshotMutex and the pending-snapshot fields die BEFORE m_engine. MainWindow::Shutdown
(MainWindow.cpp:364-384) calls StopEngineBounded(), which ignores the WaitFor(10 s) result
(:499-508): if a worker is stuck in I/O that CancelSynchronousIo cannot interrupt (dead SMB/cloud
share - the P1-5 engine class), the window is destroyed while workers are still alive. A worker
that copied a callback before Shutdown's Set*Callback(nullptr) can then invoke
PostProgress/PostItemState/PostEngineState (:1647-1686) during ~CopyEngine's unbounded Cancel+Wait,
locking a destroyed std::mutex or touching destroyed MainWindow state -> use-after-free (or a hung
process exit). Normal (non-hung) shutdown is safe because WaitFor joins all workers first.
Fix: own the engine with a std::unique_ptr declared as the LAST member and reset it at the end of
Shutdown (after clearing callbacks and after the bounded wait) so the engine - and its join - is
destroyed while the snapshot/UI members are still alive; or declare m_engine last; additionally
gate Post* on an atomic "UI/engine torn down" flag and log/report WaitFor timeouts instead of
ignoring them.

**UI-2 (P2) - lost terminal-state message.** m_running is cleared only in OnSnapshotState when a
posted kMessageState reaches the UI (:960-986). PostEngineState (:1674-1686) resets m_statePosted
if PostMessageW fails but leaves m_hasPendingState set, and no later state transition exists to
re-post it: if that one PostMessage fails (queue pressure, window being torn down), the UI stays
m_running=true forever, with Pause/Cancel enabled against an idle engine (only closing the window
recovers). Fix: keep a pending flag and re-post from a timer/next paint when m_hasPendingState is
true; or post state via a dedicated retry loop.

**UI-3 (P2) - no run generation in snapshots.** PostProgress/PostItemState (:1647-1672) store raw
snapshots that carry no run id, and StartOperation (:1447-1455) resets the visible m_progress /
m_hasProgress / m_itemStates but not the pending snapshot fields/flags. Consequences: (a) a
coalesced progress message from the previous run can be processed after Clear/new Start and
repopulate m_hasProgress/m_progress (BuildUiModel then shows a stale progress bar/status while
idle or during the next run); (b) if an item PostMessage ever fails, the retained m_pendingItems
can be drained together with the next run's item posts, and because job ids restart at 1 the old
item states can be applied to new entries. Fix: add a monotonic run generation to the snapshot
payload (and bump it in StartOperation); discard mismatched generations; clear pending
snapshot fields under m_snapshotMutex in StartOperation/ClearEntries.

**UI-4 (P2) - renderer failure reported as success.** Renderer::Draw (Renderer.cpp:226-261) calls
EnsureRenderTarget and, when it fails, returns "m_lastError != S_OK ? m_lastError : S_FALSE"
(:231-233). EnsureRenderTarget can fail without setting m_lastError (e.g. CreateTextFormat failure,
zero client size) so Draw returns S_FALSE, which OnPaint treats as SUCCEEDED and increments
m_paintCount (MainWindow.cpp:676-681); HasRenderError() stays false because m_lastError is S_OK
(:53,496). The result is a silently blank window on a real D2D/format failure and a selftest that
can still pass (needs paintCount>=3, no error). Fix: make every non-minimized EnsureRenderTarget
failure set m_lastError (E_FAIL plus context) and return a failure HRESULT; treat S_FALSE only
for the deliberate zero-client-size/minimized case; have the selftest assert Draw returned S_OK
rather than SUCCEEDED.

**UI-5 (P2) - selftest rigor.** RunSelfTest (:386-497) (a) forces the recreate path with a manual
ReleaseDeviceResources (:468-473) instead of exercising the D2DERR_RECREATE_TARGET return from
EndDraw/Resize, so the actual error-recovery branch is untested; (b) verifies the copy with
file-size equality only (:450-457), so a same-size corrupt copy would pass (the lead's external
SHA-256 check is not part of the harness); (c) ignores quitReceived (:485-496) and never asserts
the engine reached Completed or the shutdown order; (d) performs one resize and one recreate
cycle only (no repeated resize/recreate leak check); (e) never exercises WM_DPICHANGED. It also
has no way to inject a D2D failure. Fix: assert Draw==S_OK on the post-recreate frame, compare
a hash, REQUIRE quitReceived and engine Completed, loop N resize/recreate cycles while checking
handle/COM counts if practical, and (test-only) inject a renderer failure to prove the selftest
exits non-zero.

**UI-6 (P2) - error state is sticky and RECREATE is fatal in Resize.** m_lastError is set on
Resize failure (Renderer.cpp:100-104) but never cleared on a later successful Draw
(:251-260), and Resize treating D2DERR_RECREATE_TARGET as a fatal stored error can turn a
recoverable device loss into a permanent HasRenderError=true (exit code 1 / selftest failure,
MainWindow.cpp:662,496). Fix: on Resize failure reset the target; if hr == D2DERR_RECREATE_TARGET
just invalidate and let the next paint recreate; clear m_lastError after a fully successful
Draw/device recreation.

**UI-7 (P2) - partial text-format initialization.** EnsureRenderTarget checks only
"if (!m_textNormal)" (Renderer.cpp:140) before creating the six formats (:155-182). If, say,
m_textSmall creation fails after m_textNormal succeeded, the function returns false but keeps the
partial set; the next call skips the whole block (m_textNormal non-null) and creates the render
target, so Draw returns success with null text formats and all text silently disappears. Fix:
create all six into locals and attach only when all succeed (or test all six in the guard).

**UI-8 (P2) - hit-test/row-render off-by-one.** Renderer::DrawList draws the first row at
listFrame.top + 1.0f (Renderer.cpp:305-309) while HitTest maps y to row with
(dip.y - listFrame.top)/rowHeight and no +1 inset (MainWindow.cpp:1150-1157). At each row boundary
the 1 DIP band selects the neighbouring row (visually ~1.5 px at 150% DPI). Fix: share one helper
that maps y to row: row = scrollOffset + floor((dip.y - (listFrame.top + 1.0f))/rowHeight), clamped.

**UI-9 (P2) - item-snapshot cost scales badly.** Every coalesced kMessageItem drains
m_pendingItems and calls RecomputeEntryStates (MainWindow.cpp:946-958), which scans all entries,
all id vectors and does a std::map lookup per id (:1206-1248). With 3 item-state posts per file
this is O(files^2) map work for a large single-directory job (10k files ~ hundreds of millions of
lookups; 100k files will visibly freeze the UI), contradicting DESIGN §14/§20 responsiveness for
multi-GB jobs. Fix: maintain an id->entry index and update only the affected entry (or mark dirty
and recompute at <=20 Hz together with progress), or aggregate per-entry counters in PostItemState.

**UI-10 (P2) - UI-thread blocking on start and close.** StartOperation runs
PathUtils::ScanDirectory synchronously on the UI thread (MainWindow.cpp:1402-1445): scanning a
large tree or a slow network share freezes the window (no paint, no cancel), which is the
long-standing "synchronous scan" deferral. StopEngineBounded blocks the UI in WaitFor(10 s)
without pumping messages (:499-508), so closing during a dead-share copy freezes the window for
up to 10 s before DestroyWindow. Fix: run the scan on a worker with cancel/progress (or at least
budget-chunk it with message pumping); pump messages during the bounded wait and publish a
"Cancelling..." state.

**UI-11 (P2) - phase-1 deferrals vs DESIGN.** Not implemented yet (expected for Phase 1, listed
so acceptance is explicit): tray icon/menu and minimize/close-to-tray (DESIGN §11);
settings dialog + settings.json (§12); shell context menu + SendTo (§10) and the matching
--sources/--move command line (main.cpp:25-44 only handles --selftest/--copy-*); updater (§13);
the Ask conflict dialog (§9) - the UI sets the conflict callback to null
(MainWindow.cpp:646) and its policy cycle is Overwrite/Skip/Rename only (:1370-1376), so
ConflictPolicy::Ask (the DESIGN default) is unreachable and conflicts silently overwrite.
The close-while-running guard IS present (:735-757) and is visual-only (no sound).

**UI-12 (P2) - drop-list dedupe cost.** AddPaths builds a vector of normalized keys and does a
linear std::find per incoming path (MainWindow.cpp:1270-1312), with one NormalizePath
(GetFullPathName) syscall per path: dropping thousands of files is O(n^2) work on the UI thread.
Fix: unordered_set<std::wstring> of the same canonical keys.

**UI-13 (P2) - coarse per-entry status/progress.** RecomputeEntryStates maps a directory entry to
a single aggregate (Copying/Paused/Failed/Cancelled/Done/Skipped/Queued) from child states
(MainWindow.cpp:1206-1248), and GetRow shows per-file progress as completed-children/total
(:1701-1726). A single file therefore shows no byte progress while copying, a directory can flip
to Failed while siblings are still pending, and a mixed Done/Skipped set shows Skipped. Cosmetic
for Phase 1 but DESIGN §14 asks for live per-item state; fix by tracking per-entry counters and
wiring the engine's currentFileId/bytes into the matching row.

**UI-14 (P2) - per-frame D2D brush churn.** CreatePalette creates 14 solid-color brushes on every
frame (Renderer.cpp:199-224) and Draw throws them away; at 20 Hz progress repaints that is
avoidable COM churn (no leak: stack ComPtrs). ReleaseDeviceResources also resets the DirectWrite
text formats (:120-130), which are device-independent and could survive device loss. Fix: cache
brushes with the render target and rebuild them only on creation/RECREATE_TARGET; keep text
formats across device resets (they are DIP-based and DPI-independent).

**UI-15 (P2 nit) - exception safety.** WndProc/OnPaint/OnClose have no try/catch
(MainWindow.cpp:529-618,665-683). A std::bad_alloc from string building in GetRow/DrawString (or
any unexpected throw) unwinds through DispatchMessage and skips EndPaint/EndDraw, potentially
corrupting the D2D batch and terminating the process. Fix: RAII EndDraw/EndPaint guards and a
top-level try/catch in WndProc that logs/defers the error.

### 9.2 Verified clean / strengths (checked, no defect found in this pass)

- D2D object lifetime: factory, DirectWrite factory, render target and text formats are ComPtr
  RAII; brushes are stack-allocated per frame and released deterministically; no GetAddressOf
  misuse found on live objects (creation always targets a fresh ComPtr); EndDraw's
  D2DERR_RECREATE_TARGET branch drops the device-dependent objects and the next paint recreates
  them; BeginDraw/EndDraw are paired (no early return between them); OnSize only Resizes the
  existing target and releases nothing on the normal path. No leak was found by reading; the
  selftest only exercises one recreate cycle (UI-5).
- Cross-thread bridge: worker callbacks do nothing but fill a mutex-protected snapshot and
  PostMessage (PostProgress/PostItemState/PostEngineState); no worker touches HWND, D2D or the
  model; message ids WM_APP+1/+2/+3/+10 are unique in the WM_APP range; a failed PostMessage
  never dereferences UI state; callbacks are cleared in OnDestroy/Shutdown before DestroyWindow
  on the normal path; conflict callbacks are disabled so worker threads cannot block on the UI.
- Shutdown (normal path): WM_CLOSE -> visual guard (no sound) -> Cancel -> bounded WaitFor(10 s)
  -> DestroyWindow -> WM_DESTROY clears callbacks and PostQuitMessage; OnClose is re-entrancy
  guarded by m_closing; double WM_CLOSE/double Shutdown are safe; run loop exits on WM_QUIT and
  main returns the renderer error code. The selftest drives this exact path and leaves no
  SuperCopy.exe behind.
- Input/state: virtualized list bounds are clamped (scrollOffset clamped in ComputeLayout :1102
  and ScrollTo :1536; renderer clips and bounds rows), scrollbar fraction is clamped, mouse
  coordinates are converted through the same DPI-aware PixelToDip used for layout, drag-drop
  uses HDROP paths (spaces are not re-parsed), AddPaths normalizes/long-path-prefixes and skips
  missing items, buttons are guarded by m_running at both hit-handler and model level, the edit
  control is repositioned/rescaled on resize and DPI change, and multi-select Ctrl/Shift plus
  keyboard navigation are implemented. The 1 DIP hit-test inset mismatch is UI-8.
- Win7 compatibility plumbing: dynamic GetDpiForWindow/GetDpiForMonitor lookups with system-DPI
  fallback, PerMonitorV2 manifest embedded through resource.rc with /MANIFEST:NO, Win7/8/8.1/10
  supportedOS ids, COM STA init/uninit balance, and no post-Win7 link-time imports were found.
- Manifest/CMake: RC language enabled, resource.rc compiles only for the Win32 exe, tests and the
  static CRT configuration are unchanged; engine suite still green (section 0 item 9).

### 9.3 UI Phase 1 verdict

**GO-WITH-NITS.** Phase 1 is a functional, correctly-structured first UI: the window renders via
Direct2D/DirectWrite with the required toolbar/list/advanced/status layout, worker->UI crosses
only through a coalesced snapshot + PostMessage bridge, the close path cancels and bounded-waits,
and the verified binary passes --selftest (x3), an 8 MiB copy with a SHA-256 match, and the full
engine suite. There is no P0 and no finding that blocks continued UI development.
Before shipping/Phase-2 sign-off: fix **UI-1** (engine owned by a unique_ptr declared last /
destroyed while UI members are alive, and stop ignoring WaitFor timeouts) and close the
selftest blind spots **UI-4/UI-5** (real D2D failure must fail the harness; assert exact S_OK,
hash, quit and Completed). Then the P2 list: UI-2/UI-3 (snapshot robustness), UI-6/UI-7
(renderer error/format recovery), UI-8 (hit-test), UI-9/UI-10 (large-job and scan responsiveness),
and the Phase-2 items in UI-11 (tray/settings/shell/updater/Ask). The visual and input design is
otherwise sound for Phase 1.

### 9.4 Focused re-check after task-12 (src/ui 22:50-23:01, SuperCopy.exe 23:05:18)

Method: read the changed UI files only (MainWindow.h/.cpp, Renderer.h/.cpp, main.cpp) and the
fixed paths listed in the task, then ran the shipped binary read-only (section 0 item 10):
--selftest x3 exit 0; --selftest --fail-render x2 exit 1; copy selftest exit 0 with a SHA-256 match;
engine suite still 4396/70 green; 0 leftover processes. No source file was modified.

#### 9.4.1 Fixed items verified (details)

- UI-1 FIXED. The engine is now std::unique_ptr<CopyEngine> declared LAST (MainWindow.h:216-218)
  so it is destroyed before the snapshot mutex/UI state; Shutdown resets it explicitly at
  MainWindow.cpp:442-453 while every UI member is still alive, and the timeout path clears
  callbacks, releases (leaks) the engine and sets a non-zero quit code instead of destroying
  under live workers (OnDestroy :793-810 sets the WM_QUIT code). Worker->UI Post* functions gate
  on m_tornDown before touching snapshot state (:1953-2018). Reordering review found no new
  lifetime hole: DestroyWindow happens before the engine reset, no UI member is used after
  OnDestroy, and GDI objects are freed after the engine. Residual: N5 (accepted last resort).
- UI-2 FIXED. A failed PostMessage now recovers via the post-on-paint hook
  (OnPaint -> EnsureSnapshotPosts :819-820), a 200 ms retry timer (:749-754,1212-1231) and
  re-arming from each Post* failure (:1964-1971,1988-1995,2010-2017).
  Residual: N2 (the re-arm calls SetTimer from worker threads).
- UI-3 FIXED. Snapshots carry a run generation (MainWindow.h:185-203); Post* stamps it and
  OnSnapshotProgress/Item/State drop mismatched payloads (:1099-1165); StartOperation joins the
  previous run, bumps the generation and clears pending progress/state/items before starting
  (:1738-1761). The stale one-frame-progress and id-reuse scenarios are closed.
- UI-4 FIXED. Renderer::Draw returns real failures: only a zero client area yields S_FALSE
  (Renderer.cpp:198-236,277-327); injected failure returns E_FAIL (:283-288). m_lastDrawResult is
  recorded per frame and only S_OK increments m_paintCount (MainWindow.cpp:827-837).
- UI-5 FIXED. RunSelfTest asserts S_OK per frame, exercises WM_DPICHANGED, runs 3 resize +
  forced-recreate cycles (each must be S_OK and !HasError), requires Completed + SHA-256 +
  WM_QUIT and a minimum paint count (MainWindow.cpp:466-572). The negative path is proven:
  --selftest --fail-render exits 1 (verified twice, main.cpp:37-39,72-75). Residual: N4.
- UI-6 FIXED. A fully successful EndDraw clears m_lastError (Renderer.cpp:314-327); a Resize
  D2DERR_RECREATE_TARGET now drops the target and lets the next paint recreate instead of
  recording a fatal error (:100-105). Residual: N3.
- UI-7 FIXED. EnsureTextFormats creates all six formats into locals and attaches only when all
  succeeded (Renderer.cpp:142-196); EnsureBrushes is likewise all-or-nothing (:238-275).
- UI-8 FIXED. Renderer.h defines kListContentInset/ListRowRect/ListRowFromY (:103-120); DrawList
  uses ListRowRect (:357,371) and HitTest uses ListRowFromY (MainWindow.cpp:1396-1402), so the
  row inset and boundary mapping are identical in both paths.
- UI-9 FIXED. m_itemIdToEntry (id -> entry index) plus per-entry counters
  (MainWindow.h:165-167) make ApplyItemStateToEntry O(1) (MainWindow.cpp:1516-1526); the index is
  rebuilt on add/remove/clear/run-start/terminal (BuildEntryIndex :1496-1530; called from
  AddPaths :1591-1595, RemoveSelected :1621, ClearEntries :1643, StartOperation :1761,
  OnSnapshotState :1172), so no map-invalidation hole was found.
- UI-10 FIXED. StopEngineBounded pumps messages every <=50 ms slice instead of blocking
  (MainWindow.cpp:579-620); OnClose/OnDestroy/Shutdown cooperate through m_shutdownTimedOut so a
  timeout is reported and the engine is not destroyed under live workers
  (:793-810,902-924,424-453). Residual: N1.
- UI-12 FIXED. AddPaths keeps an unordered_set of normalized keys (MainWindow.h:160,
  MainWindow.cpp:1556-1620: lazy rebuild on size mismatch, insert-before-validate/erase, rebuild
  after removal); PathKey uses NormalizePath + lower-case (:175-181). Dedupe is O(1) per item.
- UI-14 FIXED. Brushes are cached with the render target (m_paletteValid, EnsureBrushes
  Renderer.cpp:238-275), invalidated on creation/RECREATE_TARGET/Release (:127-133,234,315-318);
  DirectWrite text formats now survive device loss (:127-133,142-196).
- UI-15 FIXED. WndProcThunk catches escaped exceptions (:639-661), OnUnhandledException routes
  them through a normal close (:843-850), OnPaint is exception-guarded and uses an RAII
  EndPaintGuard (:55-65,813-841), and Renderer::Draw wraps drawing calls in try/catch and
  EndDraws before returning (:296-327).

#### 9.4.2 New findings from the re-check (N1..N5)

N1 (P2) - PumpPendingMessages can spin forever on a pending WM_QUIT.
Refs: MainWindow.cpp:622-637 (the WM_QUIT branch re-posts and continues without incrementing
dispatched), call sites :607 (StopEngineBounded), :922 (OnClose), :799 (OnDestroy), :428
(Shutdown). Because PeekMessage returns the just-reposted WM_QUIT again, any call with a WM_QUIT
already in the queue loops forever on the UI thread. Current flows post WM_QUIT only after the
last pump (OnDestroy :810) and the normal close reaches the pump before any quit, so the bug is
latent - but any future code that pumps while shutting down after an external/early quit (or a
second window) would hang the UI. Fix: on WM_QUIT, re-post at most once and break/return (or
record quitReceived and stop pumping; OnDestroy will post the quit again).

N2 (P2) - Worker threads now call SetTimer(target, ...) in the retry path.
Refs: MainWindow.cpp:1964-1971, 1988-1995, 2010-2017. This breaks the stated bridge invariant
("worker -> UI only via mutexed snapshot + PostMessage; no worker touches HWND/D2D/model") and
relies on a cross-thread window timer that can fail or race window destruction; if it fails, the
only remaining retry triggers are a later paint or a later worker signal - the exact
loss-of-final-state case UI-2 is meant to close. Fix: own one retry timer on the UI thread (arm
it during a run from OnCreate/StartOperation; it is a cheap 200 ms WM_TIMER that calls
EnsureSnapshotPosts) and have Post* only set an atomic retry flag; alternatively use a
UI-thread-owned message-only helper window. No worker should call SetTimer with a UI HWND.

N3 (P2 nit) - m_noClientArea is stale across failures.
Refs: Renderer.cpp:209-221 (only set true on the zero-size path, not cleared before the
GetClientRect failure check), :289-291 (S_FALSE when m_noClientArea). After a minimized frame a
genuine GetClientRect failure is reported as "no client area" instead of the real error (HasError
still catches it in the selftest, so this is misclassification, not a false pass). Fix: set
m_noClientArea=false at the start of EnsureRenderTarget and clear it whenever a real failure is
returned.

N4 (P2 nit) - selftest still ignores the shutdown result and reuses a stale frame result.
Refs: MainWindow.cpp:466-572 (pumpMessagesFor discards the WM_QUIT wParam; there is no check of
m_shutdownTimedOut/m_uiException; m_lastDrawResult is not reset before each forced repaint). An
earlier S_OK can satisfy a later per-frame check, and only the practically unreachable case
(copy OK but close timed out) would return ok=true despite a non-zero quit code. Fix: capture the
quit code, reset m_lastDrawResult=S_FALSE before each Invalidate/UpdateWindow, and require
!m_shutdownTimedOut && !m_uiException.

N5 (P2, accepted last resort) - leaked engine on timeout and its theoretical callback window.
Refs: MainWindow.cpp:442-453 (release + m_uiException), :793-810 (quit code), :1953-2018 (gate).
The leak avoids an unbounded join and a hung process exit; callbacks are cleared first and Post*
is gated, so the only residual is a callback copied just before Set*Callback(nullptr) that is
descheduled until after MainWindow is destroyed: it would read m_tornDown on freed memory (a
theoretical UAF). If Shutdown (rather than WM_CLOSE/OnDestroy) is the path that times out,
m_uiException is set after the exit code was chosen, so the non-zero code may not surface.
Acceptable for Phase 1 only because it requires a 10 s abort failure, the process is exiting and
the WM_CLOSE path already returns non-zero; harden later with a callback token owned outside
MainWindow (shared_ptr<atomic>) and include the flags in main's return code.

#### 9.4.3 Status and verdict

Status: UI-1..UI-9, UI-12, UI-14, UI-15 FIXED; UI-10 FIXED with residual N1; UI-2 fixed with
residual N2; UI-5 fixed with residual N4; UI-6 fixed with residual N3; UI-1 accepted with N5.
UI-11 remains OPEN (deferred Phase-2 scope); UI-13 remains OPEN (out of this re-check scope).
New: N1/N2 are P2 defects in the newly added retry/pump code; N3/N4/N5 are nits/residuals.
No P0 or P1 remains.

**Verdict: GO-WITH-NITS (UI Phase 1).** The P1 shutdown-lifetime issue is properly fixed and the
fixed items are verified, including the negative render-failure test (exit 1 twice), SHA-256 copy
verification and a green engine suite with no leftover processes. Before Phase-2 sign-off, fix
the two small P2s in the new code - N1 (pump must not re-post WM_QUIT in a loop) and N2 (retry
timer must be owned by the UI thread, not armed from workers) - and note N3/N4; N5 is an accepted
last-resort trade-off. UI-11 (tray/settings/shell/updater/Ask/--sources) is the remaining
functional scope, and UI-13 (live per-item progress) is a known refinement.

---

## 10. Phase 2 Part 1 audit (task-16): tray icon, settings dialog, JSON persistence

Scope: src/core/Settings.h/.cpp (new), src/ui/TrayIcon.h/.cpp (new), src/ui/SettingsDialog.h/.cpp
(new), the MainWindow integration, src/main.cpp, src/resource.rc, src/app.manifest, src/app.ico.
Engine API untouched. Method: full read of all new/changed files, every lifecycle/threading path
traced, and read-only runs of the shipped binary (section 0 item 11): suite 4513 assertions / 81
cases green (settings-only filter 117/11); --selftest exit 0 twice; --selftest --fail-render exit
1; a --settings-dialog probe opened the real modal window, closed it via WM_CLOSE, then closed the
main window -> process exit 0, 0 leftovers. No source file was modified.

### 10.1 Findings (severity-sorted)

| ID | Sev | Title | Primary refs |
|----|-----|-------|--------------|
| PH2-1 | P1 | Tray icon is never re-registered after an Explorer restart (no TaskbarCreated handling); a hidden window becomes unreachable | MainWindow.cpp:794-796,1240-1243; TrayIcon.cpp:38-68 |
| PH2-2 | P2 | No-sound policy is violated by MessageBox/TaskDialog icons (balloons are correctly NIIF_NOSOUND) | MainWindow.cpp:1173,1194-1198,2315; SettingsDialog.cpp:371-373 |
| PH2-3 | P2 | soundEnabled is persisted and shown in the dialog but never consumed anywhere | SettingsDialog.cpp:237-238,349; Settings.h:37; Settings.cpp:710,774 |
| PH2-4 | P2 | Settings dialog is a fixed 610-DIP-tall window; on common 125%/200% screens the bottom buttons clip below the work area | SettingsDialog.cpp:20-21,263-273,440-457 |
| PH2-5 | P2 | Settings dialog keyboard reachability: edit fields lack WS_TABSTOP and the custom window class relies on DM_GETDEFID for Enter/Esc | SettingsDialog.cpp:195-206,242-258,385-416,481-496 |
| PH2-6 | P2 | Tray commands stay live while the modal settings dialog is open: nested Settings dialogs, or tray Exit destroys the owner under the modal loop | MainWindow.cpp:794-796,1025-1048,1110-1138,1208-1249 |
| PH2-7 | P2 | Tray Exit while hidden + running parents the close-while-running dialog to the hidden window | MainWindow.cpp:1061-1068,1167-1179,1208-1213,1215-1244 |
| PH2-8 | P2 | Close-while-running dialog defaults to the destructive "Cancel & Exit" button | MainWindow.cpp:1179,1194-1198 |
| PH2-9 | P2 | JSON robustness nits: UTF-8 BOM rejected, U+0000 accepted into path strings, duplicate keys last-wins, nesting cap 32 | Settings.cpp:136-168,170-173,408-433 |
| PH2-10 | P2 | Atomic-save residuals: fixed .tmp name collides across instances, crash leaves stale .tmp, corrupt file is silently reset and later overwritten (no backup) | Settings.cpp:852-866,870-896; MainWindow.cpp:875-882 |
| PH2-11 | P2 | Settings file APIs fail for relative paths (the extended-length prefix is applied to a relative path) | Settings.cpp:505-507,538-540,857-860 |
| PH2-12 | P2 | A persisted "ask" conflict policy is silently downgraded to Overwrite when the settings dialog is saved | SettingsDialog.cpp:130-143,333-338; Settings.cpp:643-663 |
| PH2-13 | P2 | Settings dialog does not handle WM_DPICHANGED and is not resizable; moving it to another monitor does not rescale | SettingsDialog.cpp:385-416,459-479 |
| PH2-14 | P2 | Test gaps: parser lacks BOM/invalid-UTF-8/surrogate/depth/duplicate tests; tray TaskbarCreated/hide-show and the settings dialog are untested; no NIIF_NOSOUND assertion | tests/test_settings.cpp; MainWindow.cpp:526-571 |

**PH2-1 (P1) - no TaskbarCreated re-registration.** Refs: MainWindow.cpp:794-796 (the only tray
message case), :1240-1243 (close-to-tray hides the window), TrayIcon.cpp:38-68 (Add/Update/Remove;
once m_added is true, Add() turns into Update()). No RegisterWindowMessageW(L"TaskbarCreated") or
equivalent handler exists anywhere in src/ (grep 0). Windows removes notification-area icons when
Explorer restarts (crash, logoff/logon, shell restart). The app then keeps running with
m_trayAvailable still true and, if the window is hidden via closeToTray/minimizeToTray, has no
tray icon and no taskbar button: the user cannot reopen or exit it without Task Manager. Fix:
register the broadcast message at startup; on receipt set m_trayAvailable=false, force TrayIcon to
drop its m_added state (Remove/Reset), re-Add the icon and UpdateTrayText; add a manual test
(kill/restart explorer.exe). TrayIcon needs a ReAdd/Reset API because Add() currently degrades to
Update() once added.

**PH2-2 (P2) - no-sound policy.** The app's only balloon path, TrayIcon::ShowBalloon
(TrayIcon.cpp:77), always ORs NIIF_NOSOUND and there is no PlaySound/MessageBeep anywhere (grep 0)
- good. But modal prompts still use sound-producing icons: ShowInfo uses MB_OK | MB_ICONINFORMATION
(MainWindow.cpp:2315), the TaskDialog fallback uses MB_ICONWARNING (:1198), the settings-dialog
validation error uses MB_ICONWARNING (SettingsDialog.cpp:371-373), and the close-while-running
TaskDialog sets pszMainIcon = TD_WARNING_ICON (:1173). MessageBox with MB_ICON* plays the system
notification sound; TaskDialog with an icon may also be audible depending on system settings.
DESIGN section 21 and the acceptance criteria say "no sounds". Fix: use icon-less MessageBox
(MB_OK only) for ShowInfo/validation and drop or verify the TaskDialog icon; keep NIIF_NOSOUND on
all balloons; add a manual no-sound check to the acceptance list.

**PH2-3 (P2) - soundEnabled is dead UI.** The setting is persisted (Settings.cpp:710,774), shown
as "Enable sounds (off by default)" (SettingsDialog.cpp:237-238) and read back (:349), but no
engine/UI path consumes it - the only other references are the selftest roundtrip
(MainWindow.cpp:544,557). A user can enable it and nothing happens; it also contradicts the
visual-only policy by implying sound support. Fix: remove the checkbox/field for v1 (keep the JSON
field for forward compatibility but document it as ignored), or wire it once a sound feature is
actually approved (it would still need to default to false).

**PH2-4 (P2) - settings dialog clips on small/high-DPI screens.** The dialog client is fixed at
580 x 610 DIP (SettingsDialog.cpp:20-21) with a fixed 562-DIP button row (:263-273) and only
+16/+40 physical border allowance (:440-441); position is clamped to the monitor work area
(:449-456) but the content is not scaled or scrollable. At 1366x768 @125% the effective work
height is about 600 DIP and at 1080p @200% about 540 DIP, so the Save/Cancel row (and the log
settings above it) falls below the visible area; the user must use the keyboard or resize the
monitor settings. Fix: compute the client height from the available work area and either scale
the DIP layout down / compress rows, or make the dialog resizable with a vertical scrollbar (and
clamp the minimum); at minimum move Save/Cancel to the top or add a keyboard-only note. This is a
usability defect, not data loss (Tab+Space/Enter can still save on a full keyboard).

**PH2-5 (P2) - settings dialog keyboard reachability.** The numeric/text edits are created with
WS_BORDER | ES_NUMBER | ES_AUTOHSCROLL but no WS_TABSTOP (SettingsDialog.cpp:195-206, :242-244,
:252-258), so Tab navigation skips Workers/Buffer/Small-file/Log path/Retry/Timeout - mouse-only.
The dialog is a custom window class (:459-462) driven by IsDialogMessageW (:492-495); for a
non-#32770 window DefWindowProc does not answer DM_GETDEFID, so Enter on the default Save button
is not guaranteed, and Esc/Cancel is not explicitly handled (no WM_KEYDOWN case, :385-416). Fix:
add WS_TABSTOP to the edits; handle VK_RETURN -> WM_COMMAND IDOK and VK_ESCAPE -> WM_COMMAND
IDCANCEL explicitly (or host the controls in a real dialog template and use DialogBoxIndirect);
add keyboard mnemonics (&Workers, etc.).

**PH2-6 (P2) - tray commands are active during the modal settings dialog.** The owner is disabled
(SettingsDialog.cpp:477-479) but posted tray messages are still dispatched by the dialog's message
loop; OnTrayMessage -> OnTrayMenuCommand (MainWindow.cpp:794-796, :1110-1138) can run Settings
again (OpenSettings has no re-entrancy guard, :1025-1048), producing a second nested dialog, or
run Exit (ExitApplication -> WM_CLOSE, :1208-1213) which destroys the main window and therefore
its owned dialog while the dialog loop is unwinding. No crash was found (the dialog's context
survives, m_hwnd becomes null and ShowInfo/Invalidate guard it), but the state transitions are
confusing and untested. Fix: add m_settingsOpen (set/clear around SettingsDialog::Show) and ignore
tray Settings/Exit (or disable the tray menu entirely) while a modal dialog is open.

**PH2-7 (P2) - close-while-running dialog while the window is hidden.** Tray Exit while the window
is hidden in the tray and a transfer is running calls ExitApplication -> WM_CLOSE -> OnClose ->
ShowCloseWhileRunningDialog with hwndParent = m_hwnd (hidden) and
TDF_POSITION_RELATIVE_TO_WINDOW (MainWindow.cpp:1061-1068, :1167-1179, :1208-1213, :1215-1244).
A dialog parented/positioned relative to a hidden window can appear off-screen or behind other
windows, so the user may not see the choice the app is blocked on. Fix: call ShowFromTray() before
showing the dialog when m_trayHidden, or center a top-level TaskDialog on the monitor of the
cursor/tray and parent it to nullptr/a hidden message window.

**PH2-8 (P2) - destructive default button.** When the tray is unavailable the TaskDialog default is
101 ("Cancel & Exit"), and with the tray it is 100 ("Minimize to Tray") (MainWindow.cpp:1179);
the MessageBox fallback uses MB_DEFBUTTON2, which is "No = Cancel and exit" (:1194-1198). Pressing
Enter on a dialog that appears while data is being written therefore cancels the transfer (and,
in the no-tray case, exits the app). Fix: default to "Abort" (102) - keep running - or
MB_DEFBUTTON3, and require an explicit click/tab for the destructive choices.

**PH2-9 (P2) - JSON robustness nits (no memory-safety bug found).** The parser is strict and
bounded: 1 MiB file cap (Settings.cpp:25,554-560), strict token/number grammar, depth cap 32
(:170-173), surrogate validation (:408-433), integer range checks + Clamp. Remaining robustness
gaps: (a) a UTF-8 BOM is not skipped (:136-168, first byte 0xEF fails "expected a JSON object"), so
a Notepad-saved settings file is treated as corrupt and silently replaced by defaults; (b) a
U+0000 escape is accepted and produces a NUL inside std::wstring path fields (:408-433 +
Utf8ToWide) - later consumed by c_str()-based APIs it would truncate silently; (c) duplicate keys
are accepted last-wins without documentation (:145-168); (d) the depth cap 32 would reject a
deeply nested future object that a forward-compatible client might write. Fix: strip a UTF-8 BOM
before parsing, reject NUL/control characters in logPath/updateFeedUrl, document the duplicate-key
policy, and keep the depth cap (an error is acceptable, but mention it in the error text).

**PH2-10 (P2) - atomic save residuals.** The write is correctly ordered (WriteFileBytes uses a
RAII ScopedHandle so the file is closed before MoveFileExW REPLACE_EXISTING | WRITE_THROUGH;
Settings.cpp:505-535, :852-867) and the temp is deleted on failure; the unit test asserts no .tmp
is left (tests/test_settings.cpp:196-197). Residuals: (a) the temp name is the fixed
<file>.tmp - two app instances or a second save can collide (CreateFileW share 0 -> one save
fails, or last-writer wins); (b) a crash between write and rename leaves a stale .tmp that is never
swept; (c) a corrupt/unparseable settings.json resets to Defaults (Settings.cpp:870-896) with only
a status-bar text (MainWindow.cpp:875-882), then a later save overwrites the original - the user's
settings are lost with no backup. Fix: unique temp name (PID + counter/GUID), sweep stale temps on
load/save, rename a corrupt file to settings.json.bad before falling back, and surface the warning
prominently; optionally a single-instance mutex for the app.

**PH2-11 (P2) - relative-path API bug.** ReadFileBytes/WriteFileBytes/SaveToFile call
PathUtils::ToExtendedPath(path) directly (Settings.cpp:505-507, :538-540, :857-860).
ToExtendedPath prefixes the extended-length prefix to any non-UNC path, including relative ones,
so Settings::SaveToFile(L"settings.json") / LoadFromFile on a relative name produces an invalid
extended path and fails. Production always uses DefaultStoragePath() (%APPDATA%\SuperCopy\
settings.json, absolute) and the selftest uses an absolute temp path, so this is latent, but the
API is public. Fix: normalize with PathUtils::NormalizePath first (or reject non-absolute paths
with a clear error).

**PH2-12 (P2) - persisted Ask is silently downgraded.** Settings::Clamp/JSON accept
defaultConflictPolicy = "ask" (Settings.cpp:643-663) and the engine supports Ask, but the dialog
combo only offers Overwrite/Skip/Rename: FillPolicyCombo maps Ask to Overwrite
(SettingsDialog.cpp:130-143) and ReadControls writes Overwrite unless Skip/Rename is selected
(:333-338). Opening and saving the dialog therefore changes a hand-edited "ask" policy to
"overwrite" without telling the user. Fix: preserve the loaded Ask value unless the user changes
the combo, or reject "ask" on load with a visible warning until the Ask prompt UI exists
(DESIGN section 9 default is Ask).

**PH2-13 (P2 nit) - settings dialog DPI change.** The dialog handles no WM_DPICHANGED
(SettingsDialog.cpp:385-416): dragging it to a monitor with a different DPI leaves fonts and
layout at the old scale (blurry/oversized) and it is not resizable. The main window handles DPI
properly. Fix: handle WM_DPICHANGED in SettingsWndProc (recreate fonts, re-scale control
positions/sizes, adjust the window rect) or explicitly scope the dialog to the owner's DPI with a
documented limitation.

**PH2-14 (P2) - test gaps.** tests/test_settings.cpp (11 cases, 117 assertions) covers defaults,
round-trip, missing/empty files, unknown keys, malformed basics, clamping, policy names, save/load
and no-tmp; it does not cover UTF-8 BOM, invalid UTF-8, surrogate pairs, depth cap, duplicate
keys, a locked/read-only target file, or concurrent saves. Tray integration is only exercised by
TrayIcon::SelfTest (add/modify/delete a probe icon) inside --selftest (MainWindow.cpp:565-571);
TaskbarCreated re-registration, hide/show from tray, close-to-tray, the tray menu and the whole
settings dialog are untested (the --settings-dialog flag is manual only). No test asserts
NIIF_NOSOUND or the sound-off default beyond the settings round-trip. Fix: add parser edge-case
cases, a TrayIcon/SettingsDialog unit-test seam or an extended --selftest (hide/show + re-add
logic), and a static grep-style check that every Shell_NotifyIcon balloon sets NIIF_NOSOUND.

### 10.2 Verified clean / strengths

- Tray lifecycle: Add/Update/Remove/dtor are consistent; Remove is called in OnDestroy before the
  window is destroyed and again harmlessly in ~TrayIcon; menus are DestroyMenu'd and none of the
  paths leak GDI/USER objects (fonts/brushes/icons are shared or explicitly deleted). SelfTest
  proves real Shell_NotifyIconW add/modify/delete and is required by --selftest (exit 0 twice).
- No-sound balloon path: TrayIcon::ShowBalloon is the only NIF_INFO caller and always sets
  NIIF_NOSOUND (TrayIcon.cpp:70-85); there is no PlaySound/MessageBeep/sndPlaySound in src (grep
  0); the settings default and every fallback keep soundEnabled false (Settings.h:37,
  Settings::Defaults, FromJson defaults, LoadFromFile failure -> Defaults, MainWindow fallback).
- JSON parser safety: strict grammar, 1 MiB cap, depth 32, surrogate validation, integer
  range checks, no index underflow/overflow or unbounded allocation paths found; unknown keys are
  skipped for forward compatibility; malformed input always fails cleanly and the caller falls
  back to defaults.
- Atomic persistence: temp handle is closed before MoveFileExW REPLACE_EXISTING | WRITE_THROUGH;
  failure paths delete the temp; the round-trip test asserts the .tmp is gone; the target is only
  replaced after a complete successful write.
- Modal lifecycle: owner is disabled after the dialog is shown and re-enabled on every exit path
  (accepted, cancelled, WM_CLOSE, WM_QUIT); fonts are deleted, system brushes are not owned, the
  window class is registered once; the live probe verified the real dialog opens, closes and the
  app then exits 0 with 0 leftovers.
- UI-thread invariants: every TrayIcon call (add/update/balloon/menu) and Settings load/save runs
  on the UI thread; worker->UI still crosses only the coalesced snapshot + PostMessage channel and
  the N2 retry flag (workers never call SetTimer/HWND APIs).
- Settings/UI integration: settings are loaded before the first frame, applied to CopyOptions,
  and a load failure never blocks startup; close-to-tray/minimize-to-tray respect explicit Exit
  (m_exitRequested) and the "tray unavailable" fallbacks; close-while-running offers
  minimize/cancel/abort and never cancels silently; ShutdownFailure()/renderer errors are folded
  into the process exit code.
- Win7 compatibility plumbing: TaskDialog via the manifest-activated Common-Controls v6 (with a
  MessageBox fallback), dynamic GetDpiForWindow, and no post-Win7 link-time imports found.

### 10.3 Deferred / out of scope for this part

Single-instance enforcement (and concurrent settings writes), logging implementation (the log path
and verbosity are persisted but unused), updater, shell context menu/SendTo and --sources/--move
parsing, the Ask conflict dialog, full localization/accessibility/mnemonics, and settings
migration/backup policy. Phase 2 Part 1 itself (tray, settings dialog, JSON persistence) is
functionally complete.

### 10.4 Verdict

**GO-WITH-NITS.** Tray + settings dialog + JSON persistence are functional, memory-safe on the
paths reviewed, and verified (suite 4513/81 green, settings tests green, --selftest x2, fail-render
negative, live dialog open/close/exit with no leftovers). (Statuses re-checked in section 11.1
after the Part 2 fixes: PH2-1..PH2-14 are fixed; see 11.1.) There is no P0. The one P1 (PH2-1,
missing TaskbarCreated re-registration) should be fixed before Phase 2 sign-off because it can
strand a tray-hidden app after an Explorer restart; it is a small, well-scoped fix. Then the
P2 list: PH2-2/PH2-3 (no-sound policy - the balloon path is correct but MessageBox/TaskDialog icons
and the dead sound toggle still violate the visual-only rule), PH2-4/PH2-5/PH2-13 (dialog usability
on small/high-DPI screens and keyboard reachability), PH2-6/PH2-7/PH2-8 (tray/modal interactions and
safe defaults), PH2-9/PH2-10/PH2-11/PH2-12 (JSON/save/relative-path/policy nits), and PH2-14 (test
coverage). NIIF_NOSOUND enforcement on balloons and the sound-off default are verified correct.

---

## 11. Phase 2 Part 2 audit (task-18): shell integration, CLI, updater, PH2 re-check

Scope: src/core/ShellIntegration.h/.cpp (new), src/core/Updater.h/.cpp (new), the changed
MainWindow/tray/settings-dialog code, src/main.cpp, tests (test_shell_integration, test_updater,
test_tray, expanded test_settings), CMakeLists. Engine API untouched. Method: full read of all
new/changed files, every handle/thread/registry lifecycle traced, read-only runs of the shipped
binary (section 0 item 12), a temporary HKCU shell install/uninstall probe (state restored) and
window-enumeration CLI probes. No source file was modified.

### 11.1 Re-check of PH2-1..PH2-14 (task-16 findings)

| ID | Status | Evidence |
|----|--------|----------|
| PH2-1 | FIXED | TaskbarCreated registered (MainWindow.cpp:919), handled before the switch (:783-786), OnTaskbarCreated re-adds (:1223-1236); TrayIcon::ReAdd/Add force a real NIM_ADD (TrayIcon.cpp:38-58, header :48-50); --selftest simulates Explorer restart and hide/show (:576-591) |
| PH2-2 | FIXED | zero MB_ICON* in src; TaskDialog sets pszMainIcon = nullptr (MainWindow.cpp:1388-1389); ShowInfo/ShowSilentMessage use MB_OK only (:2551, SettingsDialog.cpp:392-395); NIIF_NOSOUND is structural in TrayIcon::BalloonInfoFlags (TrayIcon.h:52-55) and asserted by tests/test_tray.cpp |
| PH2-3 | FIXED | sound checkbox removed; ReadControls forces result.soundEnabled = false (SettingsDialog.cpp:384-385); the JSON field stays for compatibility (Settings.cpp:777,850) |
| PH2-4 | FIXED (nit remains) | two-column 720x430-DIP layout with Save row at 384 DIP (SettingsDialog.cpp:18-24,198-296), position clamped (:582-589); no clamp when the scaled window is larger than a very small work area - see PH2B-10 |
| PH2-5 | FIXED (nit remains) | WS_TABSTOP on every edit/combo/check (:205-245,250-281); explicit VK_RETURN/VK_ESCAPE in WndProc and in the modal loop (:510-520,:614-636); Enter is intercepted globally, so a focused Restore/Install/Remove button cannot be activated with Enter - see PH2B-9 |
| PH2-6 | FIXED (nit remains) | m_settingsOpen guards tray commands (MainWindow.cpp:1185-1190), OpenSettings re-entry (:1094-1108) and OnClose (:1436-1439); a tray Exit while the dialog is open is silently ignored - see PH2B-12 |
| PH2-7 | FIXED | OnClose restores the hidden tray window before the close-guard dialog (:1444-1450) |
| PH2-8 | FIXED | TaskDialog default is 102/Abort -> "Abort" keeps the transfer (MainWindow.cpp:1395-1396); fallback MessageBox uses MB_DEFBUTTON3 (:1411-1415) |
| PH2-9 | FIXED | UTF-8 BOM stripped (Settings.cpp:810-816); NUL rejected (:290-292) and control characters rejected in strings (:396); duplicate-key and nesting behaviour covered by tests/test_settings.cpp:256; suite 4638/98 green |
| PH2-10 | FIXED | unique temp <target>.<pid>.<n>.tmp (Settings.cpp:517-522), stale sweep >1h + legacy temp (:539-570), SaveToFile normalizes and uses them (:920-944), BackupCorruptFile moves corrupt JSON to .bad and OnCreate calls it (MainWindow.cpp:933-945); tests cover sweep/backup |
| PH2-11 | FIXED | NormalizeIoPath = ToExtendedPath(NormalizePath(path)) used by read/write/save/load (Settings.cpp:512-515,573,605,920,978); relative-path test added |
| PH2-12 | FIXED | DialogContext::policyTouched set only on CBN_SELCHANGE (SettingsDialog.cpp:504-506); ReadControls preserves the loaded policy otherwise (:354-362); test asserts Ask preservation |
| PH2-13 | FIXED | WM_DPICHANGED resizes to the suggested rect and relayouts fonts/controls (SettingsDialog.cpp:468-484,522-536) |
| PH2-14 | PARTIAL | tests grew to 98 cases / 4638 assertions (settings BOM/NUL/surrogates/depth/dups/backup/sweep/relative/locked, updater semver/parse/SHA/offline, tray silence, shell builders); still missing an automated Install/Uninstall test, any updater network-success/redirect test, CLI parsing tests, and dialog keyboard/DPI tests - see PH2B-13 |

Verdict on the re-check: all 13 actionable PH2 items are fixed as claimed; PH2-14 is improved but
the test gaps below remain. No regression in the engine suite or --selftest.

### 11.2 New findings (severity-sorted)

| ID | Sev | Title | Primary refs |
|----|-----|-------|--------------|
| PH2B-1 | P1 | Updater thread is joined without a bound on shutdown; a slow/stalled feed can freeze close | MainWindow.cpp:957-967,1296-1312; Updater.cpp:274,342-378 |
| PH2B-2 | P2 | Update download/verify/apply is not wired: the app only checks; feed digest ignored, no download UI/apply/restart | MainWindow.cpp:1336-1352; Updater.h:42-52; Updater.cpp:395-499,631-639 |
| PH2B-3 | P2 | WinHTTP redirect policy is not configured; GitHub asset downloads normally 302 to a CDN | Updater.cpp:266-325 |
| PH2B-4 | P2 | DownloadFile leaves a partial file on failure and does not normalize the destination path | Updater.cpp:334-339,360-374 |
| PH2B-5 | P2 | Win7 TLS 1.2 is not explicitly enabled for WinHTTP (GitHub requires TLS 1.2) | Updater.cpp:266-281 |
| PH2B-6 | P2 | CLI relative file sources preload but fail at copy time (engine gets a relative path) | MainWindow.cpp:2165,2306; CopyEngine.cpp:967; PathUtils.cpp:55-73 |
| PH2B-7 | P2 | CLI failure modes are silent, unknown flags ignored, no end-of-options marker | main.cpp:34-75,115-120 |
| PH2B-8 | P2 | Shell integration: no SHChangeNotify, no rollback on partial install, no multi-select model, empty parent keys left | ShellIntegration.cpp:126-133,191-251 |
| PH2B-9 | P2 | Settings dialog Enter always saves; focused Restore/Install/Remove cannot be activated with Enter | SettingsDialog.cpp:510-520,614-636 |
| PH2B-10 | P2 nit | Dialog size is not clamped to the work area; DPI relayout scales by ratio instead of re-laying out from DIPs | SettingsDialog.cpp:468-484,553-595 |
| PH2B-11 | P2 nit | Release JSON parser limitations: escape handling replaces non-ASCII, no digest extraction, releaseUrl unused, numeric prerelease overflow | Updater.cpp:57-98,220-238,395-499,623-628 |
| PH2B-12 | P2 nit | Tray Exit is silently ignored while the settings dialog is open | MainWindow.cpp:1185-1190,1436-1439 |
| PH2B-13 | P2 | Test gaps: no automated shell install/uninstall, no updater network success/redirect/timeout, no CLI or dialog keyboard/DPI tests | tests/; MainWindow.cpp selftest |

**PH2B-1 (P1) - unbounded updater-thread join freezes shutdown.** The update check runs on a
std::thread (MainWindow.cpp:1296-1312) and OnDestroy calls m_updateThread.join() on the UI thread
(:964-966) before any bounded wait. WinHTTP is only bounded per call (3 s each, Updater.cpp:274)
and the read loop (:342-378) has no overall deadline: a server that dribbles one byte every ~2 s
keeps QueryDataAvailable/ReadData alive until the 2 MiB body cap - hours - so closing the app (or
WM_CLOSE/system shutdown) can hang indefinitely with a blank/frozen window, far beyond the engine's
10 s shutdown contract. Trigger: user configured an update feed URL (or left one persisted) and a
check is in flight against a slow/compromised feed. Fix: keep the HINTERNET request/session handle
reachable from the UI and WinHttpCloseHandle it (or set a cancel event checked in the loop) before a
bounded wait; add a total-deadline check inside the read loop; alternatively make the worker
detached/leakable like the UI-1 engine fallback and surface a non-zero exit code.

**PH2B-2 (P2) - updater is check-only.** CheckForUpdate is wired to the tray menu and the startup
checkbox (MainWindow.cpp:1270-1312,1648-1653), but DownloadFile and VerifySha256 have no production
caller (grep: only Updater and tests). The "update available" path shows a balloon/message with
asset name (MainWindow.cpp:1336-1352) and offers no download, verification, apply or restart. The
feed parser also ignores the asset digest field, so even future wiring has no expected SHA-256
source. DESIGN section 13 expects download + verify + apply; until then this is a check-only
updater (document it or finish the flow with digest+signature verification before executing).

**PH2B-3 (P2) - redirects.** HttpGet never sets WINHTTP_OPTION_REDIRECT_POLICY (Updater.cpp:266-325)
and rejects any non-2xx status (:322-325). GitHub API asset URLs (browser_download_url) normally
answer 302 to objects.githubusercontent.com; if WinHTTP's policy is DISALLOW (the cautious default
on some versions), DownloadFile fails with "HTTP 302". Fix: set
WINHTTP_OPTION_REDIRECT_POLICY_SAME_SCHEME (or ALWAYS with an HTTPS re-check per hop) and test with
a real 302 endpoint.

**PH2B-4 (P2) - partial downloads and relative destinations.** DownloadFile opens destPath with
CREATE_ALWAYS via ToExtendedPath without NormalizePath (Updater.cpp:334-339) so a relative
destination fails exactly like the pre-fix Settings API; on timeout/size-cap/write errors the
partial file is left at destPath (no delete), and the success path never renames atomically. Fix:
download to a unique .tmp next to the destination, delete it on every failure, fsync/close, then
MoveFileEx(REPLACE_EXISTING) after VerifySha256 succeeds.

**PH2B-5 (P2) - Win7 TLS.** WinHTTP on a stock Win7 SP1 machine does not always negotiate TLS 1.2
by default, while GitHub's API/asset hosts require TLS 1.2; the updater then fails (gracefully,
but functionally). Set WINHTTP_OPTION_SECURE_PROTOCOLS to include TLS1.2 (with a runtime fallback
for older systems) or document that fully updated Win7 is required.

**PH2B-6 (P2) - relative CLI sources.** PreloadFromCommandLine -> AddPaths stores the path exactly
as given (MainWindow.cpp:2165), and the file branch of StartOperation copies entry.path into
JobItem::source unchanged (:2303-2313). CopyEngine then calls
PathUtils::ToExtendedPath(item.source) (CopyEngine.cpp:967,856,789), which prefixes the extended
length marker to a relative path and yields an invalid name; the item fails. --sources with
relative paths is a natural command-line use (for example: SuperCopy.exe --sources file.txt). Fix:
PathUtils::NormalizePath every accepted source in AddPaths (and in Preload) and add a CLI test.

**PH2B-7 (P2) - silent CLI failures.** ParseCommandLine ignores unknown options and treats every
argument starting with two dashes as an option (main.cpp:55-70), so --sources with a missing path
opens an empty window with no error, a typo silently drops paths, and a relative source literally
named --file cannot be passed (no -- end-of-options). Add an error result to m_resultText/ShowInfo
for zero accepted sources, reject unknown options with a short message, and support -- as end of
options.

**PH2B-8 (P2) - shell integration edges.** Install writes 8 verbs + SendTo (verified live: 8/8
keys, quoted copy/move commands with %1/%V, clean idempotent uninstall), but it does not call
SHChangeNotify(SHCNE_ASSOCCHANGED) after install/uninstall (ShellIntegration.cpp:191-251), so
Explorer may not show the verbs until its own refresh; a mid-install failure leaves a partial set
(no rollback); the verbs have no MultiSelectModel, so multi-selecting N files spawns N app
instances (no single-instance guard exists); uninstall deletes only the verb subtrees and leaves
the empty shell parent keys it created. Add SHChangeNotify, best-effort rollback, and a
MultiSelectModel or documented per-item behavior.

**PH2B-9 (P2) - Enter overrides focused buttons.** The modal loop intercepts every WM_KEYDOWN
VK_RETURN and calls Save before IsDialogMessage (SettingsDialog.cpp:614-636; WndProc also handles
it at :510-520), so tabbing to "Restore defaults" or a shell "Install menu"/"Remove menu" button and
pressing Enter saves and closes instead of activating that button (Space works). Fix: only route
Enter to IDOK when the focused control is not a push button, or let the button receive the key.

**PH2B-10 (P2 nit) - dialog sizing/DPI residual.** The 720x430-DIP dialog can still exceed the work
area on very small screens at high scaling (position clamped, size not), and WM_DPICHANGED relayout
multiplies current pixel rects by the DPI ratio (SettingsDialog.cpp:468-484) rather than recomputing
from DIP constants, which can drift after repeated monitor moves. Fix: clamp size to the work area
(scrollbar/compressed layout) and rebuild the layout from DIP values on DPI change.

**PH2B-11 (P2 nit) - feed parser limits.** ParseJsonStringAt replaces every unicode escape with
'?' (Updater.cpp:85-94), so a non-ASCII tag/asset URL is corrupted; ParseLatestReleaseJson never
reads an asset digest (no integrity source) and leaves UpdateInfo::releaseUrl empty;
CompareIdentifiers uses wcstoull without ERANGE handling (Updater.cpp:220-238), so two oversized
numeric prerelease identifiers compare equal. Low risk for GitHub-style ASCII release data; fix as
part of PH2B-2.

**PH2B-12 (P2 nit) - silent tray Exit during settings.** OnTrayMenuCommand returns immediately when
m_settingsOpen (MainWindow.cpp:1185-1190) and OnClose also returns (:1436-1439), so choosing Exit
from the tray while the modal settings dialog is open does nothing and gives no feedback. Bring the
dialog to the foreground (or disable tray items) instead of silently ignoring the command.

**PH2B-13 (P2) - test gaps.** New tests are good (98 cases / 4638 assertions) and cover the
settings edge cases, semver/SHA/offline updater, tray silence and shell command builders, but:
Install/Uninstall are never exercised automatically (only my temporary HKCU probe), no test does a
real HTTPS/redirect/partial-read updater flow, no test parses a CLI command line (relative,
missing, --move, option-like names), and no test drives the settings dialog keyboard/DPI paths.
TaskbarCreated is covered only by the in-process selftest simulation. Add an HKCU install/uninstall
round-trip test with unique verb names, an injectable WinHTTP seam or local HTTPS server test for
redirects/timeouts, a ParseCommandLine unit seam, and a dialog message-loop test.

### 11.3 Verified clean / strengths

- Shell integration: HKCU-only, no elevation; all 8 verbs written for file/directory/background/
  drive with properly quoted exe + placeholder commands (verified live: install exit 0, 8/8 keys
  and the SendTo shortcut present, copy command "exe --sources %1", background move command "exe
  --move --sources %V"; uninstall exit 0 removed all keys and the shortcut and was idempotent).
  COM is initialized before the ShellLink work, the shortcut gets path/arguments/workdir/icon, and
  install/remove return a clean exit code from the hidden CLI entry points.
- CLI: valid absolute --sources paths preload and trigger the real destination picker (verified by
  window enumeration: the #32770 folder dialog appears); --move works before or after --sources;
  a missing path does not auto-start; --sources with no paths is a no-op; parsing uses
  CommandLineToArgvW and std::wstring with LocalFree, so there is no fixed-buffer overflow path.
- Updater core: HINTERNET/session/request/file handles are RAII and closed in reverse order; HTTPS
  is enforced twice (prefix check plus CrackUrl scheme check) and WINHTTP_FLAG_SECURE is used;
  3 s per-operation timeouts and 2 MiB body / 128 MiB download caps; SHA-256 via BCrypt validates a
  64-hex digest (case-insensitive), handles read errors, closes the hash/algorithm handles, and
  compares with a constant-time OR accumulation - tested with the NIST "abc" vector and a wrong
  digest; semver ordering (numeric + prerelease) and GitHub JSON parsing are unit-tested; empty
  feed, offline and http:// URLs fail cleanly with an error; the worker only writes result fields
  under m_updateMutex and wakes the UI with PostMessage.
- PH2 regression checks: all no-sound guarantees still hold (zero MB_ICON* in src, TaskDialog icon
  null, NIIF_NOSOUND on every balloon, tests/test_tray.cpp); TaskbarCreated re-add and hide/show
  are exercised by --selftest; the settings temp/backup/relative/BOM/NUL/Ask paths have explicit
  tests; suite 4638 assertions / 98 cases green; --selftest exit 0 twice; --fail-render exit 1;
  0 leftover processes; no engine changes.
- Build/compat: winhttp and bcrypt are linked for both the app and the test library; all APIs used
  are Vista+/Win7-safe (WinHTTP, BCrypt, RegDeleteTree, TaskDialog via the v6 manifest), with no
  post-Win7 hard dependency found on the reviewed paths.

### 11.4 Deferred / out of scope for this part

Updater download/apply/signature and scheduled background checks (PH2B-2), single-instance
enforcement (relevant to multi-select shell verbs), logging implementation, localization, the Ask
conflict prompt, and a live Win7 TLS test. The shell context-menu rendering itself and the
multi-select Player argument passing were verified only at the registry/command level (no Explorer
UI automation); PH2B-10/11/12 remain nits.

### 11.5 Verdict

**GO-WITH-NITS.** Phase 2 Part 2 is functionally sound on the reviewed paths: PH2-1..PH2-14 are
fixed as claimed; shell integration installs/removes the correct HKCU verbs and SendTo shortcut
(live-verified); the CLI --sources/--move flow works for absolute paths; and the updater's WinHTTP
transport, size caps, semver parsing and BCrypt SHA-256 verification are correct and unit-tested.
There is no P0 and - after the task-19 fixes re-checked in section 11.6 - no P1 either:
PH2B-1 is fixed (15 s total deadline, cooperative cancel, 2 s bounded join with detach + non-zero
exit-code fallback), PH2B-6 is fixed (AddPaths normalizes CLI sources), PH2B-8 is fixed
(SHChangeNotify, rollback, MultiSelectModel=Player, safe empty-parent removal) and PH2B-9 is fixed
(Enter activates a focused push button). The remaining P2s (updater download/apply, redirect
policy, partial download cleanup, Win7 TLS, silent CLI failures, dialog sizing, feed-parser nits,
silent tray Exit, test gaps) are backlog items, with PH2B-3/PH2B-4 needed as soon as DownloadFile
is wired. Verdict: GO-WITH-NITS (ship-ready; no release blockers).

### 11.6 Re-check after task-19 (PH2B-1, PH2B-6, PH2B-8, PH2B-9)

| ID | Status | Evidence |
|----|--------|----------|
| PH2B-1 | FIXED (nit remains) | UpdaterCancel (stop + published request, Updater.h:18-24); 15 s total deadline and cooperative checks in HttpGet (Updater.cpp:284-404); worker uses a shared UpdateJob and never MainWindow (MainWindow.h:229-242, MainWindow.cpp:1305-1326); OnDestroy nulls the post target, sets stop, waits 2 s on the native thread handle, joins or detaches and sets m_uiException so PostQuitMessage(1) + main's ShutdownFailure fold give a non-zero exit (MainWindow.cpp:957-980,993-995; main.cpp:132-137); new [Updater] cancellation test (tests/test_updater.cpp:68-85) |
| PH2B-6 | FIXED | AddPaths trims and runs PathUtils::NormalizePath before duplicate/storage (MainWindow.cpp:2173-2190), so the engine receives an absolute source; live probe: relative --sources sample.txt opens the destination picker (preload accepted). No automated relative-copy test yet |
| PH2B-8 | FIXED (residual nits) | SHChangeNotify(SHCNE_ASSOCCHANGED) after install/uninstall/rollback (ShellIntegration.cpp:56-59 (calls at :235,:258,:291)); MultiSelectModel=Player written for all 8 verbs (:243, live key check); best-effort rollback deletes our verb trees + SendTo shortcut on any write/shortcut failure (:224-257); uninstall removes a <target>\shell parent only when it is empty via TryRemoveEmptyKey (:61-74,285-290). Residuals: rollback also removes a pre-existing working install; Player + %1 multi-select argument passing needs a manual Explorer check; no automated shell test |
| PH2B-9 | FIXED (code-verified) | ActivateFocusedPushButton requires a direct-child Button with BS_PUSHBUTTON/BS_DEFPUSHBUTTON, sends BM_CLICK and suppresses the default Save (SettingsDialog.cpp:468-486); both WndProc WM_KEYDOWN and the modal loop route Enter through it (:530-543,:645-652). Live focus automation was blocked (AttachThreadInput returned false), so keyboard activation is code-verified; the default-Save path still works |

Residual nits from the fix review:
- PH2B-1: UpdaterCancel::request is published by Updater but never closed by the owner (MainWindow
  only sets stop), so the documented "close the HINTERNET to interrupt" path is unused; the 2 s
  bounded detach already prevents the hang, but closing the handle would let the worker exit quickly
  and avoid the exit-code-1 penalty for any in-flight check on close. Closing or removing the field
  is a small cleanup. The new test covers the pre-cancelled path, not a mid-transfer cancel or the
  15 s deadline (a slow local HTTPS server would be needed).
- PH2B-6: no automated end-to-end copy test for a relative CLI source; the normalization fix is
  direct and the picker probe proves preload, but a copy test would close the loop.
- PH2B-8: rollback deletes the pre-existing SuperCopy verbs/shortcut even if the failure happened
  before the install modified them, so a failed upgrade can lose a working integration; a manual
  Explorer multi-select test (and optionally a shell integration test using unique verb names) is
  still missing.
- PH2B-9: keyboard activation could not be exercised by UI automation here; a manual Tab+Enter
  check on Restore/Install/Remove is recommended.

Final verdict: **GO-WITH-NITS (ship-ready)**. No P0/P1 remains; the task-19 fixes resolve the
shutdown-freeze P1 and the three P2s (relative CLI sources, shell refresh/rollback/multi-select,
Enter-on-button). Remaining items are the documented P2 backlog (updater download/apply, redirects,
partial-download cleanup, Win7 TLS, silent CLI errors, dialog sizing/DPI nits, feed parser nits,
silent tray Exit, test gaps).
