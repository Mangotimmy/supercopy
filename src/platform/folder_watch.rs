//! Continuous folder watch sync via overlapped `ReadDirectoryChangesW` (Feature #8).
//!
//! Opens the watched directory with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED`,
//! listens for create/modify/delete/rename events on a background thread with clean RAII
//! cancellation (no leaked handles or abandoned kernel buffers), and debounces rapid bursts
//! before invoking the caller's callback.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
    FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

use crate::core::path_utils::{to_extended_path, to_wide};

/// Kind of filesystem mutation observed inside a watched folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEventKind {
    Created,
    Modified,
    Deleted,
    RenamedOld,
    RenamedNew,
}

/// Debounced change event emitted by [`FolderWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub kind: WatchEventKind,
    pub relative_path: String,
}

/// RAII background directory watcher using `ReadDirectoryChangesW`.
pub struct FolderWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event: usize,
    thread: Option<JoinHandle<()>>,
}

impl FolderWatcher {
    /// Starts watching `root` (optionally `recursive`), coalescing bursts over `debounce_ms`
    /// before invoking `on_batch`.
    pub fn start<F>(
        root: &Path,
        recursive: bool,
        debounce_ms: u64,
        mut on_batch: F,
    ) -> Result<Self, String>
    where
        F: FnMut(Vec<WatchEvent>) + Send + 'static,
    {
        let root_buf: PathBuf = root.to_path_buf();
        let ext = to_extended_path(&root_buf.to_string_lossy());
        let wide = to_wide(&ext);

        // SAFETY: wide is NUL-terminated; handle is transferred to the watcher thread and closed on exit.
        let dir_handle = unsafe {
            CreateFileW(
                PCWSTR::from_raw(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(|e| format!("open watch directory {}: {e}", root.display()))?;

        // SAFETY: manual-reset event for clean stop signaling.
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| {
            unsafe {
                let _ = CloseHandle(dir_handle);
            }
            format!("CreateEventW(stop): {e}")
        })?;

        // SAFETY: manual-reset event for overlapped ReadDirectoryChangesW.
        let io_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| {
            unsafe {
                let _ = CloseHandle(dir_handle);
                let _ = CloseHandle(stop_event);
            }
            format!("CreateEventW(io): {e}")
        })?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);
        let dir_raw = dir_handle.0 as usize;
        let stop_raw = stop_event.0 as usize;
        let io_raw = io_event.0 as usize;

        let handle = thread::Builder::new()
            .name("supercopy-folder-watch".to_string())
            .spawn(move || {
                let dir_h = HANDLE(dir_raw as *mut c_void);
                let stop_h = HANDLE(stop_raw as *mut c_void);
                let io_h = HANDLE(io_raw as *mut c_void);

                let mut buf = vec![0u8; 64 * 1024];
                let mut pending: BTreeMap<String, WatchEventKind> = BTreeMap::new();
                let mut last_event_at: Option<Instant> = None;
                let debounce = Duration::from_millis(debounce_ms.max(10));

                let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE;

                let mut ov = Box::new(OVERLAPPED::default());
                ov.hEvent = io_h;

                while !stop_flag_bg.load(Ordering::SeqCst) {
                    let mut bytes_ret = 0u32;
                    // SAFETY: `ov` and `buf` remain pinned on the heap until IO completes or is cancelled.
                    let issued = unsafe {
                        ReadDirectoryChangesW(
                            dir_h,
                            buf.as_mut_ptr() as *mut c_void,
                            buf.len() as u32,
                            recursive,
                            filter,
                            Some(&mut bytes_ret),
                            Some(&mut *ov),
                            None,
                        )
                    };
                    if issued.is_err() {
                        break;
                    }

                    let wait_ms = if pending.is_empty() {
                        250u32
                    } else {
                        debounce_ms.min(50) as u32
                    };
                    let handles = [stop_h, io_h];
                    // SAFETY: both handles are valid for the lifetime of this thread.
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
                    if wait == WAIT_OBJECT_0 {
                        // Stop signaled: cancel pending overlapped IO and wait before freeing `ov`/`buf`.
                        unsafe {
                            let _ = CancelIoEx(dir_h, Some(&*ov));
                            let mut ignored = 0u32;
                            let _ = GetOverlappedResult(dir_h, &*ov, &mut ignored, true);
                        }
                        break;
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        let mut transferred = 0u32;
                        // SAFETY: io_h signaled completion of `ov`.
                        let ok = unsafe { GetOverlappedResult(dir_h, &*ov, &mut transferred, false) }
                            .is_ok();
                        if ok && transferred > 0 {
                            parse_notify_buffer(&buf[..transferred as usize], &mut pending);
                            last_event_at = Some(Instant::now());
                        }
                    } else {
                        // Timeout while waiting: cancel current overlapped request so we can flush debounce.
                        unsafe {
                            let _ = CancelIoEx(dir_h, Some(&*ov));
                            let mut transferred = 0u32;
                            if GetOverlappedResult(dir_h, &*ov, &mut transferred, true).is_ok()
                                && transferred > 0
                            {
                                parse_notify_buffer(&buf[..transferred as usize], &mut pending);
                                last_event_at = Some(Instant::now());
                            }
                        }
                    }

                    if !pending.is_empty() {
                        if let Some(t) = last_event_at {
                            if t.elapsed() >= debounce {
                                let batch: Vec<WatchEvent> = pending
                                    .iter()
                                    .map(|(p, &k)| WatchEvent {
                                        kind: k,
                                        relative_path: p.clone(),
                                    })
                                    .collect();
                                pending.clear();
                                last_event_at = None;
                                on_batch(batch);
                            }
                        }
                    }
                }

                // Flush any remaining debounced events before exit.
                if !pending.is_empty() {
                    let batch: Vec<WatchEvent> = pending
                        .into_iter()
                        .map(|(p, k)| WatchEvent {
                            kind: k,
                            relative_path: p,
                        })
                        .collect();
                    on_batch(batch);
                }

                // SAFETY: thread owns `dir_h` and `io_h` (`stop_h` is closed in `Drop`).
                unsafe {
                    let _ = CloseHandle(io_h);
                    let _ = CloseHandle(dir_h);
                }
            })
            .map_err(|e| {
                unsafe {
                    let _ = CloseHandle(dir_handle);
                    let _ = CloseHandle(stop_event);
                    let _ = CloseHandle(io_event);
                }
                format!("spawn folder watcher thread: {e}")
            })?;

        Ok(Self {
            stop_flag,
            stop_event: stop_raw,
            thread: Some(handle),
        })
    }

    /// Signals the watcher thread to stop and waits for it to exit cleanly.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.stop_event != 0 {
            let h = HANDLE(self.stop_event as *mut c_void);
            // SAFETY: stop_event is still open until Drop.
            unsafe {
                let _ = SetEvent(h);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop();
        if self.stop_event != 0 {
            let h = HANDLE(self.stop_event as *mut c_void);
            self.stop_event = 0;
            // SAFETY: thread has joined, so we are the sole owner of `stop_event`.
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

fn parse_notify_buffer(buf: &[u8], pending: &mut BTreeMap<String, WatchEventKind>) {
    let mut offset = 0usize;
    let hdr_size = std::mem::size_of::<FILE_NOTIFY_INFORMATION>();
    while offset + hdr_size <= buf.len() {
        // SAFETY: `buf` is read via `read_unaligned` within bounds.
        let info = unsafe {
            std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION)
        };
        let name_byte_len = info.FileNameLength as usize;
        let name_start = offset + 12; // offsetof(FILE_NOTIFY_INFORMATION, FileName)
        if name_start + name_byte_len <= buf.len() {
            let utf16_len = name_byte_len / 2;
            let mut wide = Vec::with_capacity(utf16_len);
            for i in 0..utf16_len {
                let lo = buf[name_start + i * 2];
                let hi = buf[name_start + i * 2 + 1];
                wide.push(u16::from_le_bytes([lo, hi]));
            }
            let rel = String::from_utf16_lossy(&wide);
            let kind = match info.Action {
                FILE_ACTION_ADDED => WatchEventKind::Created,
                FILE_ACTION_REMOVED => WatchEventKind::Deleted,
                FILE_ACTION_MODIFIED => WatchEventKind::Modified,
                FILE_ACTION_RENAMED_OLD_NAME => WatchEventKind::RenamedOld,
                FILE_ACTION_RENAMED_NEW_NAME => WatchEventKind::RenamedNew,
                _ => WatchEventKind::Modified,
            };
            pending.insert(rel, kind);
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        offset = offset.saturating_add(info.NextEntryOffset as usize);
    }
}
