//! Plain-text diagnostic logs for the installer, headless CLI, and self-check.
//!
//! A machine-specific failure is only debuggable after the fact, so every diagnostic is
//! persisted to a file before the process exits. Console output and message boxes are
//! conveniences on top of that file, never the only copy.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// UTC `YYYYMMDD-HHMMSS` stamp derived from the system clock (no chrono dependency).
fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = days_to_ymd(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Converts a count of days since 1970-01-01 into a civil `(year, month, day)` (UTC).
///
/// This is Howard Hinnant's `civil_from_days` algorithm, the same one `build.rs` uses for the
/// embedded build date; it avoids a date-time dependency.
fn days_to_ymd(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe as i64 + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Returns `true` when a probe file can be created in `dir` (creating the directory if needed).
///
/// The process may run at low integrity (a launcher or sandbox can label its directory), in which
/// case `%TEMP%` and `%LOCALAPPDATA%` reject writes even though they exist. Probing keeps the
/// diagnostics available exactly when they are needed.
fn can_create_files(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".sc-log-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// First writable directory for diagnostic logs.
///
/// Order: `%TEMP%`, `%LOCALAPPDATA%\SuperCopy\logs`, `<exe_dir>\SuperCopyData\logs`, the OS temp
/// directory, then the working directory. A low-integrity process skips the first two and lands
/// next to its executable, where it can still write.
pub fn log_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(temp) = std::env::var("TEMP") {
        if !temp.is_empty() {
            candidates.push(PathBuf::from(temp));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            candidates.push(PathBuf::from(local).join("SuperCopy").join("logs"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("SuperCopyData").join("logs"));
        }
    }
    candidates.push(std::env::temp_dir());
    candidates.push(PathBuf::from("."));

    for candidate in &candidates {
        if can_create_files(candidate) {
            return candidate.clone();
        }
    }
    std::env::temp_dir()
}

/// Path of the append-only log used by the installer (`<log_dir>/<name>.log`).
pub fn log_path(name: &str) -> PathBuf {
    log_dir().join(format!("{name}.log"))
}

/// Maximum size of an append-only log before it is rotated to `<name>.1.log`.
const MAX_LOG_BYTES: u64 = 1_048_576;
/// Number of timestamped snapshots kept per name in [`write_log`].
const MAX_SNAPSHOTS: usize = 20;

/// Rotates `path` to `<stem>.1<ext>` when it exceeds `max_bytes`; returns `true` when rotated.
///
/// Keeps one previous generation, so `SuperCopySetup.log` cannot grow without bound on a machine
/// where the installer is retried repeatedly.
fn rotate_if_larger(path: &Path, max_bytes: u64) -> bool {
    let too_big = std::fs::metadata(path)
        .map(|metadata| metadata.len() > max_bytes)
        .unwrap_or(false);
    if !too_big {
        return false;
    }
    let backup = path.with_extension("1.log");
    let _ = std::fs::remove_file(&backup);
    std::fs::rename(path, &backup).is_ok()
}

/// Removes older `{name}-*.txt` snapshots, keeping the newest [`MAX_SNAPSHOTS`].
fn prune_snapshots(dir: &Path, name: &str) {
    let prefix = format!("{name}-");
    let mut snapshots: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let file_name = entry.file_name().to_string_lossy().into_owned();
                    if !file_name.starts_with(&prefix) || !file_name.ends_with(".txt") {
                        return None;
                    }
                    let modified = entry
                        .metadata()
                        .and_then(|metadata| metadata.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    Some((modified, entry.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    if snapshots.len() <= MAX_SNAPSHOTS {
        return;
    }
    snapshots.sort_by(|left, right| right.0.cmp(&left.0));
    for (_, path) in snapshots.into_iter().skip(MAX_SNAPSHOTS) {
        let _ = std::fs::remove_file(path);
    }
}

/// Appends a timestamped `body` to `<log_dir>/<name>.log` and returns the log path.
///
/// Used by the installer, where successive attempts must accumulate instead of overwriting the
/// previous failure. The file is rotated once it passes 1 MiB.
pub fn append_log(name: &str, body: &str) -> Option<PathBuf> {
    let dir = log_dir();
    let path = dir.join(format!("{name}.log"));
    let _ = rotate_if_larger(&path, MAX_LOG_BYTES);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    let stamp = timestamp();
    let header = format!(
        "\n===== {stamp} UTC | pid {} | elevated {} =====\n",
        std::process::id(),
        crate::platform::security::is_process_elevated()
    );
    file.write_all(header.as_bytes()).ok()?;
    file.write_all(body.as_bytes()).ok()?;
    if !body.ends_with('\n') {
        let _ = file.write_all(b"\n");
    }
    Some(path)
}

/// Writes a fresh `<log_dir>/<name>-<timestamp>.txt` containing `title` and `body`.
///
/// Used by the CLI diagnostics and the self-check, where each run is a separate snapshot.
pub fn write_log(name: &str, title: &str, body: &str) -> Option<PathBuf> {
    let dir = log_dir();
    let path = dir.join(format!("{name}-{}.txt", timestamp()));
    let mut content = String::new();
    content.push_str(title);
    content.push_str("\n\n");
    content.push_str(body);
    if !content.ends_with('\n') {
        content.push('\n');
    }
    fs::write(&path, content).ok()?;
    prune_snapshots(&dir, name);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_to_ymd_matches_known_dates() {
        assert_eq!(days_to_ymd(0), (1970, 1, 1));
        assert_eq!(days_to_ymd(20_000), (2024, 10, 4));
    }

    #[test]
    fn timestamp_has_expected_shape() {
        let stamp = timestamp();
        assert_eq!(stamp.len(), 15, "unexpected stamp: {stamp}");
        assert_eq!(stamp.as_bytes()[8], b'-');
    }

    #[test]
    fn log_dir_is_usable() {
        let dir = log_dir();
        assert!(dir.exists(), "log directory missing: {}", dir.display());
    }

    #[test]
    fn write_log_round_trips() {
        let body = format!("probe {}\n", std::process::id());
        let path = write_log("supercopy-test-log", "Test Log", &body).expect("write log");
        let text = std::fs::read_to_string(&path).expect("read log");
        assert!(text.contains("Test Log"));
        assert!(text.contains(&format!("probe {}", std::process::id())));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rotation_keeps_one_previous_generation() {
        let path = log_dir().join(format!("supercopy-rotate-{}.log", std::process::id()));
        let backup = path.with_extension("1.log");
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
        fs::write(&path, b"hello").expect("seed log");

        assert!(!rotate_if_larger(&path, 1024), "small file must not rotate");
        assert!(rotate_if_larger(&path, 2), "oversized file must rotate");
        assert!(!path.exists());
        assert_eq!(fs::read(&backup).expect("read backup"), b"hello");
        let _ = fs::remove_file(&backup);
    }

    #[test]
    fn snapshots_are_pruned_to_the_limit() {
        let dir = log_dir().join(format!("supercopy-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create prune dir");
        for index in 0..(MAX_SNAPSHOTS + 4) {
            fs::write(dir.join(format!("probe-{index:03}.txt")), b"x").expect("seed snapshot");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        prune_snapshots(&dir, "probe");
        let remaining = fs::read_dir(&dir).expect("read prune dir").count();
        assert_eq!(remaining, MAX_SNAPSHOTS, "old snapshots must be removed");
        let _ = fs::remove_dir_all(&dir);
    }
}
