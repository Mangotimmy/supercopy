//! RAII Win32 handle wrappers — port of the helpers in `src/core/Common.h`.
//!
//! COM ownership needs no custom wrapper in Rust: `windows` COM interfaces are owning values and
//! Release themselves in `Drop`. Use `Option<T>` where the C++ code used `ComPtr<T>`.

use std::fmt;

use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::FindClose;

// FormatMessageW is not exposed by the fixed `windows` feature set (Win32_System_Diagnostics_Debug
// is deliberately absent). It is a stable kernel32 export available since Windows 2000, so a
// direct declaration keeps the C++ message formatting byte-compatible without adding features.
#[allow(non_snake_case)]
#[link(name = "kernel32")]
extern "system" {
    fn FormatMessageW(
        dwflags: u32,
        lpsource: *const core::ffi::c_void,
        dwmessageid: u32,
        dwlanguageid: u32,
        lpbuffer: *mut u16,
        nsize: u32,
        parguments: *const *const i8,
    ) -> u32;
}

const FORMAT_MESSAGE_ALLOCATE_BUFFER: u32 = 0x0000_0100;
const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0000_0200;
const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x0000_1000;

/// A Win32 HANDLE closed with `CloseHandle` on drop (port of `ScopedHandle`).
///
/// `INVALID_HANDLE_VALUE` and null are both treated as "empty", matching `ScopedHandle::IsValid`.
pub struct ScopedHandle {
    handle: HANDLE,
}

// SAFETY: a HANDLE is an opaque kernel object reference; ownership may move between threads
// (the engine moves file handles only by value and never shares one concurrently).
unsafe impl Send for ScopedHandle {}
// SAFETY: kernel handles are safe to reference from several threads; `&ScopedHandle` never closes
// the handle (only `Drop`/`reset` do, and those require exclusive access or ownership).
unsafe impl Sync for ScopedHandle {}

impl ScopedHandle {
    /// An empty wrapper (`INVALID_HANDLE_VALUE`).
    pub const fn invalid() -> Self {
        Self {
            handle: INVALID_HANDLE_VALUE,
        }
    }

    /// Wraps an already-owned handle.
    pub const fn new(handle: HANDLE) -> Self {
        Self { handle }
    }

    /// True when the handle is neither `INVALID_HANDLE_VALUE` nor null.
    pub fn is_valid(&self) -> bool {
        !self.handle.is_invalid()
    }

    /// Raw handle value for Win32 calls.
    pub fn get(&self) -> HANDLE {
        self.handle
    }

    /// Mutable slot for APIs that write a `HANDLE` through a pointer (none in the Rust port, but
    /// kept for parity with `ScopedHandle::GetAddressOf`).
    pub fn get_address_of(&mut self) -> &mut HANDLE {
        &mut self.handle
    }

    /// Gives up ownership without closing the handle.
    pub fn release(&mut self) -> HANDLE {
        let released = self.handle;
        self.handle = INVALID_HANDLE_VALUE;
        released
    }

    /// Closes the current handle (when valid) and stores `handle`.
    pub fn reset(&mut self, handle: HANDLE) {
        if self.is_valid() {
            // SAFETY: the wrapper owns a valid handle; CloseHandle failures are ignored by design
            // (same as the C++ destructor).
            let _ = unsafe { CloseHandle(self.handle) };
        }
        self.handle = handle;
    }
}

impl Drop for ScopedHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            // SAFETY: the wrapper owns a valid handle.
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

impl Default for ScopedHandle {
    fn default() -> Self {
        Self::invalid()
    }
}

impl fmt::Debug for ScopedHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ScopedHandle")
            .field(&(self.handle.0 as usize))
            .finish()
    }
}

/// A `FindFirstFileW` search handle closed with `FindClose` on drop (port of `ScopedFindHandle`).
pub struct ScopedFindHandle {
    handle: HANDLE,
}

// SAFETY: see `ScopedHandle`; ownership can move between threads.
unsafe impl Send for ScopedFindHandle {}

impl ScopedFindHandle {
    /// An empty wrapper (`INVALID_HANDLE_VALUE`).
    pub const fn invalid() -> Self {
        Self {
            handle: INVALID_HANDLE_VALUE,
        }
    }

    /// Wraps an already-owned search handle.
    pub const fn new(handle: HANDLE) -> Self {
        Self { handle }
    }

    /// True when the handle is neither `INVALID_HANDLE_VALUE` nor null.
    pub fn is_valid(&self) -> bool {
        !self.handle.is_invalid()
    }

    /// Raw handle value for `FindNextFileW`.
    pub fn get(&self) -> HANDLE {
        self.handle
    }

    /// Gives up ownership without calling `FindClose`.
    pub fn release(&mut self) -> HANDLE {
        let released = self.handle;
        self.handle = INVALID_HANDLE_VALUE;
        released
    }

    /// Closes the current search (when valid) and stores `handle`.
    pub fn reset(&mut self, handle: HANDLE) {
        if self.is_valid() {
            // SAFETY: the wrapper owns a valid search handle.
            let _ = unsafe { FindClose(self.handle) };
        }
        self.handle = handle;
    }
}

impl Drop for ScopedFindHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            // SAFETY: the wrapper owns a valid search handle.
            let _ = unsafe { FindClose(self.handle) };
        }
    }
}

impl Default for ScopedFindHandle {
    fn default() -> Self {
        Self::invalid()
    }
}

impl fmt::Debug for ScopedFindHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ScopedFindHandle")
            .field(&(self.handle.0 as usize))
            .finish()
    }
}

/// Alias that documents the port's COM ownership rule: `Option<T>` plays the role of `ComPtr<T>`
/// (the interface value is ref-counted and released on drop).
pub type ComPtr<T> = Option<T>;

/// Last Win32 error code (`GetLastError`).
pub fn last_error_code() -> u32 {
    // SAFETY: GetLastError has no preconditions.
    unsafe { GetLastError().0 }
}

/// Formats a Win32 error code through `FormatMessageW`, exactly like
/// `FormatErrorMessage` in `src/core/Common.h` (system message, no insert expansion, trailing
/// whitespace trimmed).
pub fn format_error_message(error_code: u32) -> String {
    if error_code == 0 {
        return "Success".to_owned();
    }

    let mut buffer: *mut u16 = std::ptr::null_mut();
    // SAFETY: with FORMAT_MESSAGE_ALLOCATE_BUFFER, `buffer` receives a LocalAlloc'ed string that
    // is freed below with LocalFree.
    let length = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_ALLOCATE_BUFFER
                | FORMAT_MESSAGE_FROM_SYSTEM
                | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            error_code,
            0, // MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT)
            &mut buffer as *mut *mut u16 as *mut u16,
            0,
            std::ptr::null(),
        )
    };

    if length == 0 || buffer.is_null() {
        return format!("Error {error_code}");
    }

    // SAFETY: FormatMessageW wrote `length` UTF-16 code units into the allocated buffer.
    let mut message =
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(buffer, length as usize) });
    // SAFETY: the buffer was allocated by FormatMessageW and must be released with LocalFree.
    unsafe {
        let _ = LocalFree(HLOCAL(buffer as *mut core::ffi::c_void));
    }

    while message.ends_with('\r') || message.ends_with('\n') || message.ends_with(' ') {
        message.pop();
    }
    message
}

/// Formats the thread's last Win32 error (`GetLastError`).
pub fn last_error_string() -> String {
    format_error_message(last_error_code())
}

/// Self-cleaning test directory under `target/test-tmp` (never the OS temp directory, whose ACLs
/// can block the worker threads on locked-down machines).
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A unique directory removed (including read-only files) when the value is dropped.
    pub struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        /// Creates `target/test-tmp/supercopy_test_<tag>_<pid>_<stamp>_<counter>`.
        pub fn new(tag: &str) -> Self {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let index = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = manifest_dir.join("target").join("test-tmp").join(format!(
                "supercopy_test_{tag}_{}_{stamp}_{index}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create test directory");
            Self { path }
        }

        /// Directory path.
        #[allow(dead_code)]
        pub fn path(&self) -> &Path {
            &self.path
        }

        /// Directory path as a UTF-8 string (the engine API type).
        #[allow(dead_code)]
        pub fn as_str(&self) -> String {
            self.path.to_string_lossy().into_owned()
        }

        /// Joins a relative component and returns it as a UTF-8 string.
        pub fn join(&self, relative: &str) -> String {
            self.path.join(relative).to_string_lossy().into_owned()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            remove_tree(&self.path);
        }
    }

    fn remove_tree(path: &Path) {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let child = entry.path();
                let child_string = child.to_string_lossy().into_owned();
                let is_dir = entry
                    .file_type()
                    .map(|file_type| file_type.is_dir())
                    .unwrap_or(false);
                if is_dir {
                    remove_tree(&child);
                } else {
                    let _ = crate::core::metadata::clear_read_only(&child_string);
                    let _ = std::fs::remove_file(&child);
                }
            }
        }
        let _ = crate::core::metadata::clear_read_only(&path.to_string_lossy());
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::CreateEventW;

    #[test]
    fn scoped_handle_closes_on_drop_and_release_abandons() {
        // SAFETY: plain Win32 calls with valid arguments.
        let raw = unsafe { CreateEventW(None, true, false, windows::core::PCWSTR::null()) }
            .expect("CreateEventW");
        {
            let wrapper = ScopedHandle::new(raw);
            assert!(wrapper.is_valid());
            assert_eq!(wrapper.get(), raw);
        }
        // The handle must be closed now.
        assert!(unsafe { CloseHandle(raw) }.is_err());

        let raw = unsafe { CreateEventW(None, true, false, windows::core::PCWSTR::null()) }
            .expect("CreateEventW");
        let mut wrapper = ScopedHandle::new(raw);
        let released = wrapper.release();
        assert_eq!(released, raw);
        assert!(!wrapper.is_valid());
        assert!(unsafe { CloseHandle(released) }.is_ok());
    }

    #[test]
    fn error_message_matches_format_message() {
        assert_eq!(format_error_message(0), "Success");
        let message = format_error_message(5); // ERROR_ACCESS_DENIED
        assert!(!message.is_empty());
        assert_ne!(message, "Error 5");
    }
}
