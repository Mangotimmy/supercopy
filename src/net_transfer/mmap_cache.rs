//! Shared read-only Windows memory-mapped file cache for multi-peer / multi-worker LAN transfers (M4).
//!
//! When sending a large file to several peers concurrently, all workers share a single OS section
//! object (`CreateFileMappingW(PAGE_READONLY)`) cached by `(canonical_path, size, mtime)` via
//! `Weak<SharedFileMapping>`. Each reader maps a sliding 16 MiB view aligned to
//! `dwAllocationGranularity`, so >= 1 GiB files transfer with bounded virtual address usage and
//! fall back transparently to `std::fs::File` whenever mapping is unavailable.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::UNIX_EPOCH;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READONLY,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

/// Minimum file size to use the shared OS section cache (smaller files stay on buffered `File`).
pub const MMAP_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;
/// Sliding mapped view window size (16 MiB).
const WINDOW_SIZE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    size: u64,
    mtime_nanos: u128,
}

static MAPPING_CACHE: OnceLock<Mutex<HashMap<CacheKey, Weak<SharedFileMapping>>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<CacheKey, Weak<SharedFileMapping>>> {
    MAPPING_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn allocation_granularity() -> u64 {
    static GRAN: OnceLock<u64> = OnceLock::new();
    *GRAN.get_or_init(|| unsafe {
        let mut info = SYSTEM_INFO::default();
        GetSystemInfo(&mut info);
        (info.dwAllocationGranularity as u64).max(65536)
    })
}

/// Shared read-only Windows file mapping object (`HANDLE` from `CreateFileMappingW`).
pub struct SharedFileMapping {
    _file: File,
    mapping: HANDLE,
    size: u64,
    granularity: u64,
}

// SAFETY: `mapping` is a read-only kernel section handle safe to map concurrently from any thread.
unsafe impl Send for SharedFileMapping {}
unsafe impl Sync for SharedFileMapping {}

impl Drop for SharedFileMapping {
    fn drop(&mut self) {
        if !self.mapping.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mapping);
            }
        }
    }
}

impl SharedFileMapping {
    /// Opens or reuses a cached read-only Windows file mapping for `path`.
    pub fn open_cached(path: &Path) -> io::Result<Arc<Self>> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let meta = std::fs::metadata(&canonical)?;
        let size = meta.len();
        if size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot memory-map empty file",
            ));
        }
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let key = CacheKey {
            path: canonical.clone(),
            size,
            mtime_nanos,
        };

        if let Ok(guard) = cache().lock() {
            if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
                return Ok(existing);
            }
        }

        // Guard against hardware SEH EXCEPTION_IN_PAGE_ERROR (0xC0000006):
        // Only memory-map files on local fixed drives (DRIVE_FIXED = 3) and disallow
        // concurrent external writes/deletes while mapped (FILE_SHARE_READ only).
        {
            use windows::core::PCWSTR;
            use windows::Win32::Storage::FileSystem::GetDriveTypeW;
            let raw_s = canonical.to_string_lossy();
            let stripped = raw_s.strip_prefix(r"\\?\").unwrap_or(&raw_s);
            let bytes = stripped.as_bytes();
            let is_fixed = if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
            {
                let root: [u16; 4] = [bytes[0] as u16, b':' as u16, b'\\' as u16, 0];
                unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == 3 }
            } else {
                false
            };
            if !is_fixed {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "mmap restricted to local DRIVE_FIXED volumes",
                ));
            }
        }

        let file = OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001) // FILE_SHARE_READ only: prevents external truncation while mapped
            .open(&canonical)?;
        let file_handle = HANDLE(file.as_raw_handle() as *mut core::ffi::c_void);
        let mapping = unsafe {
            CreateFileMappingW(file_handle, None, PAGE_READONLY, 0, 0, None)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("CreateFileMappingW: {e}")))?
        };
        if mapping.is_invalid() {
            return Err(io::Error::last_os_error());
        }

        let shared = Arc::new(Self {
            _file: file,
            mapping,
            size,
            granularity: allocation_granularity(),
        });

        if let Ok(mut guard) = cache().lock() {
            guard.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
                return Ok(existing);
            }
            guard.insert(key, Arc::downgrade(&shared));
        }

        Ok(shared)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn reader(self: &Arc<Self>) -> SharedFileReader {
        SharedFileReader {
            mapping: Arc::clone(self),
            cursor: 0,
            view: MEMORY_MAPPED_VIEW_ADDRESS {
                Value: std::ptr::null_mut(),
            },
            view_offset: 0,
            view_len: 0,
        }
    }
}

/// Sliding-window `Read` cursor over a [`SharedFileMapping`].
pub struct SharedFileReader {
    mapping: Arc<SharedFileMapping>,
    cursor: u64,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    view_offset: u64,
    view_len: usize,
}

// SAFETY: Each `SharedFileReader` owns its own mapped view exclusively.
unsafe impl Send for SharedFileReader {}

impl SharedFileReader {
    fn unmap_current(&mut self) {
        if !self.view.Value.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(self.view);
            }
            self.view.Value = std::ptr::null_mut();
            self.view_offset = 0;
            self.view_len = 0;
        }
    }

    fn ensure_window(&mut self) -> io::Result<()> {
        if self.cursor >= self.mapping.size {
            return Ok(());
        }
        let view_end = self.view_offset + self.view_len as u64;
        if !self.view.Value.is_null() && self.cursor >= self.view_offset && self.cursor < view_end {
            return Ok(());
        }
        self.unmap_current();
        let gran = self.mapping.granularity;
        let aligned_offset = (self.cursor / gran) * gran;
        let remaining = self.mapping.size.saturating_sub(aligned_offset);
        let map_len = remaining.min(WINDOW_SIZE_BYTES) as usize;
        let high = (aligned_offset >> 32) as u32;
        let low = (aligned_offset & 0xFFFF_FFFF) as u32;
        let view = unsafe { MapViewOfFile(self.mapping.mapping, FILE_MAP_READ, high, low, map_len) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        self.view = view;
        self.view_offset = aligned_offset;
        self.view_len = map_len;
        Ok(())
    }
}

impl Drop for SharedFileReader {
    fn drop(&mut self) {
        self.unmap_current();
    }
}

impl Read for SharedFileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.cursor >= self.mapping.size {
            return Ok(0);
        }
        self.ensure_window()?;
        let in_view = (self.cursor - self.view_offset) as usize;
        let avail = self.view_len.saturating_sub(in_view);
        if avail == 0 {
            return Ok(0);
        }
        let take = buf.len().min(avail);
        unsafe {
            let src = (self.view.Value as *const u8).add(in_view);
            std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), take);
        }
        self.cursor += take as u64;
        Ok(take)
    }
}

impl Seek for SharedFileReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next: i128 = match pos {
            SeekFrom::Start(offset) => offset as i128,
            SeekFrom::End(delta) => self.mapping.size as i128 + delta as i128,
            SeekFrom::Current(delta) => self.cursor as i128 + delta as i128,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        self.cursor = next as u64;
        Ok(self.cursor)
    }
}

/// Outgoing LAN file reader: uses shared OS memory mapping for large files and falls back
/// transparently to `std::fs::File` for small files or when mapping fails.
pub enum OutgoingFileReader {
    Mapped(SharedFileReader),
    File(File),
}

impl OutgoingFileReader {
    pub fn open(path: &Path, expected_size: u64) -> Result<Self, String> {
        if expected_size >= MMAP_THRESHOLD_BYTES {
            if let Ok(shared) = SharedFileMapping::open_cached(path) {
                return Ok(Self::Mapped(shared.reader()));
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004)
            .open(path)
            .map_err(|e| format!("開啟本地檔案 {} 失敗: {e}", path.display()))?;
        Ok(Self::File(file))
    }
}

impl Read for OutgoingFileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Mapped(r) => r.read(buf),
            Self::File(f) => f.read(buf),
        }
    }
}

impl Seek for OutgoingFileReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Mapped(r) => r.seek(pos),
            Self::File(f) => f.seek(pos),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!(
                "supercopy_mmap_{tag}_{}_{}_{}",
                std::process::id(),
                stamp,
                seq
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shared_mapping_reuses_section_and_reads_exact_bytes() {
        let dir = test_temp_dir("shared");
        let path = dir.join("sample.bin");
        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let m1 = SharedFileMapping::open_cached(&path).unwrap();
        let m2 = SharedFileMapping::open_cached(&path).unwrap();
        assert!(
            Arc::ptr_eq(&m1, &m2),
            "concurrent openers should share one mapping"
        );

        let mut out = Vec::new();
        m1.reader().read_to_end(&mut out).unwrap();
        assert_eq!(out, payload);

        // Verify SeekFrom::Start, SeekFrom::Current, and SeekFrom::End on SharedFileReader.
        let mut r = m1.reader();
        assert_eq!(r.seek(SeekFrom::Start(131_072)).unwrap(), 131_072);
        let mut slice = [0u8; 64];
        r.read_exact(&mut slice).unwrap();
        assert_eq!(&slice[..], &payload[131_072..131_072 + 64]);

        assert_eq!(r.seek(SeekFrom::End(-32)).unwrap(), payload.len() as u64 - 32);
        let mut tail = [0u8; 32];
        r.read_exact(&mut tail).unwrap();
        assert_eq!(&tail[..], &payload[payload.len() - 32..]);

        assert_eq!(r.seek(SeekFrom::Current(-16)).unwrap(), payload.len() as u64 - 16);
        assert!(r.seek(SeekFrom::Start(0)).is_ok());
        assert!(r.seek(SeekFrom::Current(-1)).is_err());

        drop(m1);
        drop(m2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_file_falls_back_to_regular_file_reader() {
        let dir = test_temp_dir("empty");
        let path = dir.join("empty.bin");
        std::fs::write(&path, b"").unwrap();

        assert!(SharedFileMapping::open_cached(&path).is_err());
        let mut reader = OutgoingFileReader::open(&path, 0).unwrap();
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert!(out.is_empty());

        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
