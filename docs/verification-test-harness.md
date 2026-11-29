# Verification: the disabled Rust lib unit-test harness

**Status:** **RESOLVED 2026-11-11** — the flag is removed and the ADS fixture is fixed (see §9). The
triage below is kept as the historical record of why. Residual failures in `remote::ssh` are listed
in §9.3 and belong to the SSH/SFTP owner, not to this harness change.
**Snapshot:** 2026-11-10 19:20–19:27 (Asia/Taipei), workspace `C:\Users\mangoau\Desktop\supercopy`,
`cargo 1.99.1 (5f94df478 2026-08-27)`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, Windows host,
volume `C:` = NTFS. The workspace has **no `.git`** directory, so intent can only be inferred from
the files below, not from commit messages.
**Snapshot markers:** `Cargo.toml` SHA-256 `250F29AE5890D254…`, `src\core\fs_extra.rs`
SHA-256 `C20830B6BC1D554C…` (unchanged since 2026-11-08). The tree was being edited concurrently by
other agents during the audit (the lib harness grew from 137 to 139 tests in 10 minutes), so re-run
the inventory commands below instead of trusting the counts blindly.

---

## 1. Summary

1. `Cargo.toml` declares the library target with `test = false` (`Cargo.toml:10-13`). This flag is a
   **default target-selection switch, not a compile-time exclusion**. Bare `cargo test --release`
   — the command `build.ps1` runs — never builds or runs the lib test binary, so the 30 inline
   `#[cfg(test)]` modules under `src/` (139 tests at snapshot time) are invisible to the normal
   build/test loop. Explicit `cargo test --release --lib` and `cargo test --release --all-targets`
   *do* build and run them (see §2).
2. The exclusion is **not documented as intentional anywhere**: `Cargo.toml` has no comment,
   `build.ps1` presents `cargo test --release` as the whole test suite, CI still builds the old
   C++/CMake tree, and `README.md`/`AGENTS.md`/`DESIGN.md` still describe C++/Catch2/CTest. Nothing
   mentions the flag. The only explicit test expectation in recent planning docs assumes
   `cargo test --release` covers the suite (`plan stage1.md:145`). It reads like Phase-0 scaffolding
   that was never removed, not a decision.
3. The one pre-existing failure when the harness does run is
   `core::fs_extra::tests::alternate_streams_round_trip_on_ntfs_temp`
   (`src\core\fs_extra.rs:258-273`). It is **environmental + a test-location defect, not an ADS
   defect**: the test creates its fixture under `std::env::temp_dir()` (the OS `%TEMP%`), and on a
   locked-down/sandboxed host writes there are denied (`Access Denied`); the test ignores the
   `create_dir_all` error and then panics on the first fixture write (`NotFound`). With `TEMP`/`TMP`
   pointed inside the workspace, **all 139 tests pass**, including every ADS assertion. The product
   ADS code (`copy_alternate_streams`, `write_verify_info`) is fine on NTFS.
4. **Recommendation (§7): enable the harness.** Delete the one line `test = false`
   (`Cargo.toml:13`) and move the ADS test's fixture to the existing
   `crate::core::handle::test_support::TestDir` helper (`src\core\handle.rs:249-279`), which already
   exists for exactly this reason ("never the OS temp directory, whose ACLs can block …"). Expected
   after the one-line Cargo change *alone*: 139 lib tests run; 1 failure on a `%TEMP%`-restricted
   host like this one, 0 on a normal developer/CI host. After the test-fixture change: 0 failures
   here and on normal hosts.

---

## 2. Reproduction

Run from the repository root. Commands were executed for this report; outputs quoted are from the
snapshot (other agents' concurrent edits can change the counts).

### 2.1 The normal command silently omits the lib tests

```powershell
cargo test --release
```

Observed:

* It builds/runs `unittests src\bin\keygen.rs` and `unittests src\main.rs` (0 tests each) and the 18
  integration binaries in `tests\` — there is **no `Running unittests src\lib.rs (...)` line**.
* At the start of the audit the integration binaries were green: **125 passed, 2 ignored, 0 failed**
  across 18 test files. A later re-run (19:24) hit
  `test_activation_e2e::activates_against_the_real_server_and_caches_a_verified_licence`
  ("state must record the licence uuid"), which is unrelated to this task and tracks concurrent
  licence-server work; it does not involve the lib harness.

### 2.2 Explicitly selecting the lib target runs the hidden tests

```powershell
cargo test --release --lib
```

Observed (snapshot):

```
running 139 tests
...
failures:
    core::fs_extra::tests::alternate_streams_round_trip_on_ntfs_temp
thread '...' panicked at src\core\fs_extra.rs:263:39:
called `Result::unwrap()` on an `Err` value: Os { code: 3, kind: NotFound, message: "系統找不到指定的路徑。" }
test result: FAILED. 138 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
```

### 2.3 The same harness is green when `%TEMP%` is writable

Redirect the OS temp into the workspace (the trick used to prove the ADS failure is environmental):

```powershell
$env:TEMP = Join-Path (Get-Location) 'out\testtemp'
$env:TMP  = $env:TEMP
cargo test --release --lib
```

Observed:

```
test result: ok. 139 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

The ADS test executes its real assertions in this run (copy count `Ok(1)` and the copied `:note`
stream contents), not just the setup.

### 2.4 Inventory / target-selection probes

```powershell
cargo test --release --lib -- --list          # 139 tests, 0 benchmarks (snapshot)
cargo test --release --all-targets --no-run   # includes: Executable unittests src\lib.rs (...)
```

`cargo test --release --all-targets --no-run` confirms the lib test binary is *built* under explicit
target selection even with `test = false`; only the default target selection skips it.

### 2.5 Why `%TEMP%` fails on this host (probe evidence)

A standalone `rustc`-built probe (not part of the repo) created directories/files with
`std::fs::create_dir_all` / `std::fs::write` in several roots. Results:

| Root | Result |
| --- | --- |
| `%TEMP%` (`C:\Users\…\AppData\Local\Temp`) | `Err(AccessDenied, code 5)` |
| `%LOCALAPPDATA%`, `%APPDATA%`, `%USERPROFILE%` | `Err(AccessDenied, code 5)` |
| `C:\` | `Err(AccessDenied, code 5)` |
| workspace (`out\`) | `Ok(())` |
| `%TEMP%` from PowerShell `New-Item` / `cmd /c mkdir` | `Ok` (shell processes are allowed) |

So the restriction applies to spawned compiled binaries, not to the OS temp directory itself and
not to the ADS APIs. On a normal workstation `%TEMP%` is writable and the test would not hit this.
The integration suite already avoids the issue by construction: `tests\common\mod.rs:32-37` places
`TestTempDir` under `target\integration-tmp`, not `%TEMP%`.

---

## 3. What `[lib] test = false` actually does

Cargo's per-target `test` field selects whether the target participates in **default** test runs.
Observed behaviour with `Cargo.toml:10-13` as committed:

| Command | Lib unit tests built/run? |
| --- | --- |
| `cargo test --release` (used by `build.ps1:40`) | **No** — no `src\lib.rs` unittests binary |
| `cargo test --release --lib` | **Yes** — 139 tests |
| `cargo test --release --all-targets` | **Yes** — lib test binary is in the target list |
| `cargo test --release --tests` | No lib test binary (integration targets plus the two 0-test bin unit targets) |

Consequences:

* The tests are not "deleted" or disabled at the source level; `#[cfg(test)]` is still compiled when
  the lib test target is selected. Any developer can run them today with `--lib`, but nothing in
  `build.ps1` or CI does, so they are effectively dead in practice.
* The release binary is unaffected (release profile builds the lib without `cfg(test)`).
* `cargo check`/`cargo build --release` give no signal about a broken unit test.

---

## 4. Is the exclusion intentional? (evidence)

| Source | Evidence | Verdict |
| --- | --- | --- |
| `Cargo.toml:10-13` | `[lib] name/path` then `test = false`; **no comment or rationale** next to it. | No stated intent. |
| `build.ps1:38-42` | Runs `cargo test --release`; treats non-zero exit as "Tests failed." The step reads as the full suite. | Exclusion is **inconsistent** with the build script's intent. |
| `build.cmd` | Thin wrapper for `build.ps1`; no test target knowledge. | Nothing extra. |
| `.github/workflows/ci.yml:30-40` | CI configures/builds CMake and runs `ctest`; it never invokes cargo. Last modified 2026-10-20. | CI is **stale** (C++ era) and would not catch this either way. |
| `README.md:28-37` | Build instructions are still CMake/CTest; output `build\Release\SuperCopy.exe`. | Stale docs; no mention of `test = false`. |
| `AGENTS.md:15-18,45,49` | `build.ps1`, `ctest`, "Unit tests live in `tests/` using Catch2; run via CTest"; definition of done = "all CTest tests pass". | Stale docs; no mention of the flag. |
| `DESIGN.md:53,60,344,362-364` | CMake/MSVC, Catch2, `tests/` unit tests, §19 Testing. | Stale docs; no mention of the flag. |
| `docs/design/ssh2-sftp.md:566` | "`cargo test` must stay green". | Expectation that `cargo test` is the suite. |
| `plan stage1.md:145` (and `jobs\plan stage1.md:145`) | "`cargo test --release` passes all 126 existing test cases." | Authors expected the command to cover the suite. |
| `src/core/handle.rs:249-279` | `test_support::TestDir` exists specifically because OS-temp ACLs can block on locked-down machines; used by `conflict.rs`, `engine.rs`, `metadata.rs`, `path_utils.rs`. | The team already treats `%TEMP%` as unreliable; the ADS test is the outlier. |
| Repo-wide search (before this report) | `test = false` appeared **only** in `Cargo.toml:13`; no docs, comments, scripts or workflows mention the exclusion. | No documented policy. |

**Conclusion:** there is no evidence that hiding the lib harness is intentional. It looks like
leftover Phase-0 scaffolding. If the team decides to keep it, it must be documented (today it is a
silent blind spot in `build.ps1`).

---

## 5. Dead (default-invisible) test-module inventory

30 inline test modules, **139 tests, 0 ignored**, at snapshot time. Line = `#[cfg(test)]` line.

| File | Module | Tests |
| --- | --- | --- |
| `src\core\conflict.rs` | `tests` (132) | 2 |
| `src\core\crypto_hash.rs` | `tests` (197) | 3 |
| `src\core\engine.rs` | `tests` (3906) | 12 |
| `src\core\filter.rs` | `tests` (241) | 3 |
| `src\core\fs_extra.rs` | `tests` (238) | 3 |
| `src\core\handle.rs` | `tests` (327) | 2 |
| `src\core\hash.rs` | `tests` (760) | 3 |
| `src\core\metadata.rs` | `tests` (298) | 3 |
| `src\core\path_utils.rs` | `tests` (568) | 7 |
| `src\core\queue.rs` | `tests` (191) | 8 |
| `src\core\remote\credentials.rs` | `tests` (454) | 2 |
| `src\core\remote\mod.rs` | `url_tests` (389) | 4 |
| `src\core\remote\webdav.rs` | `internal_tests` (1130) | 2 |
| `src\core\rename.rs` | `tests` (120) | 2 |
| `src\core\state_machine.rs` | `tests` (196) | 6 |
| `src\platform\activation.rs` | `tests` (1007) | 9 |
| `src\platform\block_clone.rs` | `tests` (163) | 1 |
| `src\platform\defender.rs` | `tests` (55) | 1 |
| `src\platform\disk_space.rs` | `tests` (54) | 1 |
| `src\platform\drives.rs` | `tests` (233) | 3 |
| `src\platform\license.rs` | `tests` (256) | 5 |
| `src\platform\security.rs` | `tests` (64) | 1 |
| `src\platform\settings.rs` | `tests` (2088) | 10 |
| `src\platform\shell.rs` | `tests` (1627) | 6 |
| `src\platform\topology.rs` | `tests` (285) | 6 |
| `src\platform\tray.rs` | `tests` (317) | 4 |
| `src\platform\updater.rs` | `tests` (1060) | 5 |
| `src\ui\layout.rs` | `tests` (947) | 8 |
| `src\ui\renderer.rs` | `tests` (3541) | 7 |
| `src\ui\theme.rs` | `tests` (879) | 10 |

Totals by layer: `core` 62, `platform` 52, `ui` 25 → **139**. There are also 11 in-body
`#[cfg(test)]` attributes (10 in `engine.rs`, 1 for the `handle.rs::test_support` helper) that are
not separate test modules; they are gated the same way.

Caveat: the tree is under active edit. During this audit the count moved 137 → 139 (`shell.rs`
gained two tests, `remote\mod.rs` was edited) without any Cargo change. Recompute with:

```powershell
cargo test --release --lib -- --list
```

---

## 6. Triage: `core::fs_extra::tests::alternate_streams_round_trip_on_ntfs_temp`

### 6.1 Failure signature

Panic at `src\core\fs_extra.rs:263:39` — the **first fixture write**, not an ADS assertion:

```rust
let dir = std::env::temp_dir().join(format!("sc_ads_{}", std::process::id())); // :259
let _ = std::fs::create_dir_all(&dir);                                         // :260  error ignored
let src = dir.join("a.txt");
...
std::fs::write(&src, b"main").unwrap();                                        // :263  panics NotFound
```

`create_dir_all` fails with `Access Denied` on this host (probe evidence in §2.5), the error is
discarded by `let _ =`, and the subsequent `write` fails with `NotFound` because the parent
directory never came into existence. The ADS copy assertions at `:267-271` are never reached.

### 6.2 Environmental vs real ADS defect

| Check | Result |
| --- | --- |
| Fixture root | `std::env::temp_dir()` — outside the workspace; this host denies directory/file creation there for spawned binaries (code 5). |
| Host volume | `C:` is NTFS (`Get-Volume`: `FileSystem = NTFS`), so named streams are supported. |
| Same test with `TEMP`/`TMP` redirected under `out\testtemp` | **passes**; `copy_alternate_streams` returns `Ok(1)`, `dst:note` reads back `hello`, and `write_verify_info` returns `true`. |
| Whole harness with redirected temp | 139/139 pass, 0 ignored. |
| Integration tests' fixture root | `target\integration-tmp` (`tests\common\mod.rs:32-37`) — deliberately not `%TEMP%`; green. |
| Existing in-repo helper | `handle.rs::test_support::TestDir` (`target/test-tmp`, self-cleaning) with a comment that OS temp ACLs can block on locked-down machines; `conflict.rs`, `engine.rs`, `metadata.rs`, `path_utils.rs` already use it. `fs_extra.rs` does not. |

**Verdict: environmental + test-fixture defect, not an ADS implementation defect.** The ADS code
itself is exercised successfully on NTFS once the fixture directory is writable. A FAT/exFAT
destination would legitimately have no alternate streams — the test's
`if std::fs::write(format!("{src_str}:note"), b"hello").is_ok()` guard exists for that, but it also
silently turns the test into a no-op whenever the stream write fails for *any* other reason (ACL,
path length, non-NTFS host volume), so the guard hides coverage loss.

### 6.3 Test-quality findings (lower severity)

1. `src\core\fs_extra.rs:260` — `create_dir_all` result ignored; failure surfaces 3 lines later as a
   confusing `NotFound` instead of "cannot create test directory".
2. `src\core\fs_extra.rs:267` — ADS assertions silently skipped if writing `:note` fails; no
   `#[ignore]`/skip message on filesystems without streams.
3. `src\core\fs_extra.rs:259-272` — uses the OS temp instead of the repo's `TestDir` helper and
   does not run on a locked-down/agent host (exactly the case the helper documents).
4. `%TEMP%` cleanup is best-effort (`let _ = remove_dir_all`); harmless here because the directory
   is never created on this host.

---

## 7. Recommendation

### Primary: enable the harness (one-line change) and fix the fixture

1. **`Cargo.toml:13` — remove the line** (or set `test = true`):

```toml
[lib]
name = "supercopy"
path = "src/lib.rs"
-test = false
```

   That is the exact one-line change. No other build setting needs to move.

2. **`src\core\fs_extra.rs:259-266` — use the existing test helper** in the same test:

```rust
let dir = crate::core::handle::test_support::TestDir::new("ads");
let src_str = dir.join("a.txt");
let dst_str = dir.join("b.txt");
std::fs::write(&src_str, b"main").unwrap();
std::fs::write(&dst_str, b"main").unwrap();
```

   (`TestDir::join` returns the path as a `String` — the engine API type — so the existing
   `to_string_lossy()` conversions disappear. `TestDir` is `pub(crate)` under `#[cfg(test)]`, already
   used by `conflict.rs`, `engine.rs`, `metadata.rs` and `path_utils.rs`, and cleans itself up on
   drop, so the trailing `remove_dir_all` can stay or go. The old `src`/`dst` `PathBuf` locals have
   no other use and can be removed with them.)

3. Optional hardening of the guard: fail with an explicit message when the stream write fails, or
   `#[ignore]` with a reason on non-NTFS volumes, rather than silently skipping the ADS assertions.

Expected results after step 1 alone:

* Normal developer machine / `windows-latest` CI with writable `%TEMP%`: **139/139 pass, 0 failures**
  (the ADS test uses the OS temp successfully there).
* This locked-down agent/sandbox host: **1 failure** —
  `core::fs_extra::tests::alternate_streams_round_trip_on_ntfs_temp` (`Access Denied` on `%TEMP%`,
  surfaced as `NotFound` at `fs_extra.rs:263`) — i.e. exactly the failure this report triages; no
  other lib test fails.
* After step 2 as well: **0 failures on both kinds of host** (verified here by the equivalent
  `TEMP` redirect: 139/139 green).

Cost/impact: `cargo test --release` gains the 139 tests (about +0.6 s on this host) and builds the
lib test binary; the release binary, build time for the product, and the integration suite are
unaffected. Once enabled, `build.ps1`'s existing failure check makes a broken unit test block the
build, which is the intended behaviour.

### Alternative if the team deliberately keeps the exclusion

Document it (add a comment at `Cargo.toml:13`, plus a line in `AGENTS.md`/`DESIGN.md` saying
"`cargo test --release` only runs `tests/`; run `cargo test --release --lib` separately") and make
sure at least one automation path runs the harness:

* add `cargo test --release --lib` (or `--all-targets`) to `build.ps1` and to CI, and
* require integration coverage for critical paths — note there is currently **no ADS test in
  `tests/`**: `test_copy_engine.rs` covers streaming/verify but never creates or checks an alternate
  stream. Any replacement integration test would also need a workspace-local fixture (`TestTempDir`),
  otherwise it hits the same environmental failure.

Given every documented process expects `cargo test --release` to be the suite, and all 139 tests are
green when the fixture is writable, the primary recommendation is strongly preferred.

---

## 8. Command appendix

```powershell
# 1. Show that the default command skips the lib harness (no "unittests src\lib.rs" line)
cargo test --release

# 2. Run the hidden harness and see the one ADS failure
cargo test --release --lib

# 3. Same harness with a workspace-local TEMP: all green (environmental proof)
$env:TEMP = Join-Path (Get-Location) 'out\testtemp'; $env:TMP = $env:TEMP
cargo test --release --lib

# 4. Inventory / dead-module list
cargo test --release --lib -- --list

# 5. Target selection proof: lib test binary is built when selected explicitly
cargo test --release --all-targets --no-run
```

---

## 9. Resolution (2026-11-11, task `t11`)

The primary recommendation in §7 was applied. Two files changed:

| File | Change |
| --- | --- |
| `Cargo.toml` | removed the `test = false` line from `[lib]`; no other build setting moved. `cargo test --release` (and therefore `build.ps1:40`) now builds and runs the lib test binary. |
| `src\core\fs_extra.rs` | the ADS test moved its fixture from `std::env::temp_dir()` to `crate::core::handle::test_support::TestDir` (`target/test-tmp`, self-cleaning, never the OS temp) and was renamed `alternate_streams_round_trip_on_ntfs_temp` → `alternate_streams_round_trip_on_ntfs` because it no longer uses `%TEMP%`. The ignored `create_dir_all` error and the stray `PathBuf` locals are gone; the stream-write guard now **fails on a non-FAT volume** instead of silently skipping its assertions on an NTFS volume. |

### 9.1 Result

```powershell
cargo test --release --lib
# running 205 tests
# test result: FAILED. 195 passed; 10 failed; 0 ignored; 0 measured; 0 filtered out
```

* `core::fs_extra::tests::alternate_streams_round_trip_on_ntfs` — **passes on this locked-down host
  without the `TEMP` redirect** that §2.3 needed. The ADS assertions really execute (`Ok(1)` copy
  count, `:note` contents, `write_verify_info`).
* The harness count grew from the 139 recorded in §5 to **205** because 66 new `#[cfg(test)]` tests
  landed in `core::remote::{nfs,ssh}` between the audit and this change.
* No other core/platform/ui test fails.

### 9.2 The `%TEMP%` fixture defect was not unique to the ADS test

Four more lib tests fail on this host for exactly the reason §6.1 documents — they build their
fixture under `std::env::temp_dir()` and `unwrap()` the first write, which this host denies
(`Access Denied`, code 5) for spawned binaries:

| Test | Fixture |
| --- | --- |
| `core::remote::ssh::tests::host_key_mismatch_error_mentions_mitm_and_fingerprints` | `ssh\mod.rs:1216` |
| `core::remote::ssh::tests::strict_unknown_key_is_refused_with_the_fingerprint` | `ssh\mod.rs:1242` |
| `core::remote::ssh::tests::accept_new_writes_the_key_and_then_matches` | `ssh\mod.rs:1261` |
| `core::remote::ssh::known_hosts::tests::append_entry_is_atomic_idempotent_and_readable` | `known_hosts.rs:479` |

Fix is the same one applied here (`test_support::TestDir`); the files belong to the SSH/SFTP owner
(`t3`) and were reported rather than edited by `t11`.

### 9.3 Residual lib failures (not caused by enabling the harness)

Six assertion failures remain, all in `remote::ssh` and all independent of the fixture issue:

| Test | Symptom |
| --- | --- |
| `core::remote::ssh::kex::tests::negotiation_prefers_our_order_and_detects_strict_kex` | `KexInit` decode panics: "string length 1701012595 overruns packet" (fixture or parser bug). |
| `core::remote::ssh::known_hosts::tests::matching_key_reports_match_and_other_key_reports_changed` | `Changed { key_blob: [0,0,0] }` where `Match` is expected. |
| `core::remote::ssh::known_hosts::tests::plain_wildcard_negation_and_port_matching` | same `Changed` vs `Match`. |
| `core::remote::ssh::known_hosts::tests::ipv6_and_negated_wildcards` | same `Changed` vs `Match`. |
| `core::remote::ssh::known_hosts::tests::revoked_lines_win_and_hashed_entries_match` | same `Changed` vs `Match` (line 7). |
| `core::remote::ssh::transport::tests::ciphers_and_macs_report_their_parameters` | nonce literal `[0,0,0,0,0xff×8]` does not match the asserted `[0,0,0,1]` — the literal looks truncated. |

These are reported to the SSH/SFTP owner: they were invisible until the harness was enabled, and
they are the reason `cargo test --release` is currently red. The harness itself is enabled
correctly; none of the failures touches `core::fs_extra`, `Cargo.toml` or the ADS change.

### 9.4 How to re-verify this resolution

```powershell
cargo test --release --lib alternate_streams          # the fixed ADS test only
cargo test --release --lib                            # whole harness (see §9.3 for the 10 ssh failures)
cargo test --release                                  # now includes the lib harness by default
```

