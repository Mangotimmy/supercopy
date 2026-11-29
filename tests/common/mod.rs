//! Common test utilities for SuperCopy integration tests.

#![allow(dead_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
};

/// Unique, self-cleaning temporary directory for integration tests.
pub struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    pub fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let index = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros())
            .unwrap_or(0);

        let folder_name = format!("supercopy_test_{tag}_{pid}_{timestamp}_{index}");
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp");
        let path = base_dir.join(folder_name);
        let _ = fs::create_dir_all(&path);
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn path_str(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    pub fn join_str(&self, name: &str) -> String {
        self.path.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        if self.path.exists() {
            let _ = remove_dir_all_safe(&self.path);
        }
    }
}

pub fn remove_dir_all_safe(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // Clear read-only if present
    unsafe {
        let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL);
    }

    if path.is_dir() {
        // Check for reparse point (junction / symlink)
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            // Remove junction without recursing into target
            return fs::remove_dir(path);
        }

        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let entry_path = entry.path();
                let _ = remove_dir_all_safe(&entry_path);
            }
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

pub fn create_file_with_content(path: &str, content: &[u8]) {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL);
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .expect("failed to create file");
    file.write_all(content)
        .expect("failed to write file content");
    file.flush().expect("failed to flush file");
}

pub fn create_file_with_pattern(path: &str, size_bytes: usize) {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .expect("failed to create file");

    let chunk_size = 64 * 1024;
    let mut chunk = vec![0u8; chunk_size];
    for (i, b) in chunk.iter_mut().enumerate() {
        *b = (i % 256) as u8;
    }

    let mut written = 0;
    while written < size_bytes {
        let to_write = std::cmp::min(chunk.len(), size_bytes - written);
        file.write_all(&chunk[..to_write])
            .expect("failed to write chunk");
        written += to_write;
    }
    file.flush().expect("failed to flush file");
}

pub fn compare_file_contents(path1: &str, path2: &str) -> bool {
    let mut f1 = match File::open(path1) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut f2 = match File::open(path2) {
        Ok(f) => f,
        Err(_) => return false,
    };

    let meta1 = match f1.metadata() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let meta2 = match f2.metadata() {
        Ok(m) => m,
        Err(_) => return false,
    };

    if meta1.len() != meta2.len() {
        return false;
    }

    let mut buf1 = vec![0u8; 64 * 1024];
    let mut buf2 = vec![0u8; 64 * 1024];

    loop {
        let n1 = match f1.read(&mut buf1) {
            Ok(n) => n,
            Err(_) => return false,
        };
        let n2 = match f2.read(&mut buf2) {
            Ok(n) => n,
            Err(_) => return false,
        };

        if n1 != n2 {
            return false;
        }
        if n1 == 0 {
            break;
        }
        if buf1[..n1] != buf2[..n2] {
            return false;
        }
    }

    true
}
