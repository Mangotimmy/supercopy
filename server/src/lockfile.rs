//! Exclusive lock on the data directory so two server instances can never
//! interleave appends into the same JSONL files.
//!
//! * Windows: the lock file is opened with `share_mode(0)`, meaning the OS
//!   refuses any second open (including from another process) until this handle
//!   is closed. The lock disappears with the process, so there is no stale-lock
//!   cleanup to get wrong.
//! * Unix: an atomically created pid file (`create_new`) records the owning
//!   process. If the process is gone (checked with `kill(pid, 0)`), the stale
//!   file is removed and the lock is retried; a live owner is a hard error.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = ".lock";

pub struct DataDirLock {
    path: PathBuf,
    _file: File,
}

impl DataDirLock {
    pub fn acquire(data_dir: &Path) -> io::Result<DataDirLock> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(LOCK_FILE);
        let file = acquire_platform(&path)?;
        Ok(DataDirLock { path, _file: file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // Only remove the file we own; a crashed instance's file was already
            // reclaimed by the next starter.
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
fn acquire_platform(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const NO_SHARING: u32 = 0;
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(NO_SHARING);
    match options.open(path) {
        Ok(mut file) => {
            let _ = file.set_len(0);
            let _ = writeln!(file, "pid={}", std::process::id());
            let _ = file.sync_all();
            Ok(file)
        }
        Err(e) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "data directory is locked by another supercopy-license instance ({}); \
                 stop it first, or point LICENSE_DATA_DIR at a different directory",
                e
            ),
        )),
    }
}

#[cfg(unix)]
fn acquire_platform(path: &Path) -> io::Result<File> {
    use std::io::ErrorKind;
    const MAX_ATTEMPTS: usize = 50;
    for _ in 0..MAX_ATTEMPTS {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut file) => {
                let _ = writeln!(file, "pid={}", std::process::id());
                let _ = file.sync_all();
                return Ok(file);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                match read_pid(path) {
                    Some(pid) if process_alive(pid) => {
                        return Err(io::Error::new(
                            ErrorKind::WouldBlock,
                            format!(
                                "data directory is locked by running process {}; stop it first, \
                                 or remove '{}' if you are certain it is stale",
                                pid,
                                path.display()
                            ),
                        ));
                    }
                    _ => {
                        // Stale lock (or one caught mid-write): reclaim it.
                        let _ = fs::remove_file(path);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "could not acquire the data-directory lock at '{}'",
            path.display()
        ),
    ))
}

#[cfg(unix)]
fn read_pid(path: &Path) -> Option<i32> {
    let text = fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("pid="))
        .and_then(|value| value.trim().parse::<i32>().ok())
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid <= 0 {
        return false;
    }
    // Signal 0 performs error checking only and delivers nothing.
    unsafe { kill(pid, 0) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn second_acquire_is_refused() {
        let temp = TempDir::new("lock");
        let first = DataDirLock::acquire(temp.path()).unwrap();
        let second = DataDirLock::acquire(temp.path());
        assert!(
            second.is_err(),
            "a second instance must not be able to lock the same data directory"
        );
        drop(first);
        // After release the directory can be locked again.
        DataDirLock::acquire(temp.path()).unwrap();
    }
}
