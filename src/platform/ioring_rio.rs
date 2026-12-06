//! Windows 11 `IoRing` (`kernelbase.dll`) & WinSock Registered I/O (`RIO`) Dynamic Engine — Tier 3 Feature T3-7.
//!
//! Strictly Windows 7 SP1+ safe:
//! - NEVER statically imports any Windows 11 `IoRing` or Windows 8+ `RIO` symbol.
//! - Resolves `QueryIoRingCapabilities`, `CreateIoRing`, `BuildIoRingReadFile`, `SubmitIoRing`,
//!   `PopIoRingCompletion`, and `CloseIoRing` dynamically via `GetModuleHandleW`/`LoadLibraryW` +
//!   `GetProcAddress` on `kernelbase.dll`.
//! - Probes WinSock `WSAID_MULTIPLE_RIO` dynamically via `WSAIoctl(SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER)`.
//! - [`IoRingFileReader`] transparently uses genuine Windows 11 `IoRing` submission/completion
//!   queues when available on Win11+, and falls back cleanly to standard Win32 `File::read` on
//!   Windows 7 SP1 through Windows 10.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::OnceLock;

use windows::core::{s, w, GUID};
use windows::Win32::Networking::WinSock::{
    closesocket, socket, WSAIoctl, AF_INET, IPPROTO_TCP, SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
    SOCK_STREAM,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// `IORING_VERSION_1` (Windows 11 21H2+).
const IORING_VERSION_1: u32 = 1;
/// `IORING_REF_RAW` (unregistered raw HANDLE / raw memory buffer).
const IORING_REF_RAW: u32 = 0;

/// WinSock Registered I/O extension GUID (`WSAID_MULTIPLE_RIO`).
const WSAID_MULTIPLE_RIO: GUID = GUID::from_u128(0x8509e081_96dd_4005_b165_9e2ee8c79e3f);

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RawIoRingCapabilities {
    max_version: u32,
    max_submission_queue_size: u32,
    max_completion_queue_size: u32,
    feature_flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RawIoRingCreateFlags {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct RawIoRingHandleRef {
    kind: u32,
    handle: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct RawIoRingBufferRef {
    kind: u32,
    address: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RawIoRingCqe {
    user_data: usize,
    result_code: i32,
    information: usize,
}

type HIoRing = *mut c_void;

type QueryIoRingCapabilitiesFn =
    unsafe extern "system" fn(capabilities: *mut RawIoRingCapabilities) -> i32;
type CreateIoRingFn = unsafe extern "system" fn(
    ioring_version: u32,
    flags: RawIoRingCreateFlags,
    submission_queue_size: u32,
    completion_queue_size: u32,
    h: *mut HIoRing,
) -> i32;
type BuildIoRingReadFileFn = unsafe extern "system" fn(
    io_ring: HIoRing,
    file_ref: RawIoRingHandleRef,
    data_ref: RawIoRingBufferRef,
    number_of_bytes_to_read: u32,
    file_offset: u64,
    user_data: usize,
    sqe_flags: u32,
) -> i32;
type SubmitIoRingFn = unsafe extern "system" fn(
    io_ring: HIoRing,
    wait_operations: u32,
    milliseconds: u32,
    submitted_entries: *mut u32,
) -> i32;
type PopIoRingCompletionFn =
    unsafe extern "system" fn(io_ring: HIoRing, cqe: *mut RawIoRingCqe) -> i32;
type CloseIoRingFn = unsafe extern "system" fn(io_ring: HIoRing) -> i32;

struct IoRingApi {
    query_caps: QueryIoRingCapabilitiesFn,
    create: CreateIoRingFn,
    build_read: BuildIoRingReadFileFn,
    submit: SubmitIoRingFn,
    pop_cqe: PopIoRingCompletionFn,
    close: CloseIoRingFn,
}

// SAFETY: Process-global function pointers inside `kernelbase.dll`.
unsafe impl Send for IoRingApi {}
unsafe impl Sync for IoRingApi {}

static IORING_API: OnceLock<Option<IoRingApi>> = OnceLock::new();

fn load_ioring_api() -> Option<&'static IoRingApi> {
    IORING_API
        .get_or_init(|| unsafe {
            let module = GetModuleHandleW(w!("kernelbase.dll"))
                .or_else(|_| LoadLibraryW(w!("kernelbase.dll")))
                .ok()?;
            let query_caps = GetProcAddress(module, s!("QueryIoRingCapabilities"))?;
            let create = GetProcAddress(module, s!("CreateIoRing"))?;
            let build_read = GetProcAddress(module, s!("BuildIoRingReadFile"))?;
            let submit = GetProcAddress(module, s!("SubmitIoRing"))?;
            let pop_cqe = GetProcAddress(module, s!("PopIoRingCompletion"))?;
            let close = GetProcAddress(module, s!("CloseIoRing"))?;
            Some(IoRingApi {
                query_caps: core::mem::transmute(query_caps),
                create: core::mem::transmute(create),
                build_read: core::mem::transmute(build_read),
                submit: core::mem::transmute(submit),
                pop_cqe: core::mem::transmute(pop_cqe),
                close: core::mem::transmute(close),
            })
        })
        .as_ref()
}

/// Detected Windows 11 `IoRing` capabilities on the current host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IoRingCapabilitiesReport {
    pub available: bool,
    pub max_version: u32,
    pub max_submission_queue: u32,
    pub max_completion_queue: u32,
    pub feature_flags: u32,
}

/// Queries live Windows 11 `IoRing` kernel capabilities (`available == false` on Win7–Win10).
pub fn probe_ioring_capabilities() -> IoRingCapabilitiesReport {
    let Some(api) = load_ioring_api() else {
        return IoRingCapabilitiesReport::default();
    };
    let mut raw = RawIoRingCapabilities::default();
    let hr = unsafe { (api.query_caps)(&mut raw) };
    if hr < 0 || raw.max_version < IORING_VERSION_1 {
        return IoRingCapabilitiesReport::default();
    }
    IoRingCapabilitiesReport {
        available: true,
        max_version: raw.max_version,
        max_submission_queue: raw.max_submission_queue_size,
        max_completion_queue: raw.max_completion_queue_size,
        feature_flags: raw.feature_flags,
    }
}

/// Binary layout of `RIO_EXTENSION_FUNCTION_TABLE` (`mswsock.h`, 13 function pointers).
#[repr(C)]
struct RioExtensionFunctionTable {
    cb_size: u32,
    rio_receive: usize,
    rio_receive_ex: usize,
    rio_send: usize,
    rio_send_ex: usize,
    rio_close_completion_queue: usize,
    rio_create_completion_queue: usize,
    rio_create_request_queue: usize,
    rio_dequeue_completion: usize,
    rio_deregister_buffer: usize,
    rio_notify: usize,
    rio_register_buffer: usize,
    rio_resize_completion_queue: usize,
    rio_resize_request_queue: usize,
}

/// Detected WinSock Registered I/O (`RIO`) support on the current host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WinsockRioReport {
    pub available: bool,
    pub has_send_ex: bool,
    pub has_receive_ex: bool,
}

/// Dynamically probes WinSock Registered I/O (`WSAID_MULTIPLE_RIO`) without static imports.
pub fn probe_winsock_rio() -> WinsockRioReport {
    // Ensure WinSock is initialized on this process.
    let _ = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0));
    unsafe {
        let Ok(sock) = socket(AF_INET.0 as i32, SOCK_STREAM, IPPROTO_TCP.0) else {
            return WinsockRioReport::default();
        };
        let mut guid = WSAID_MULTIPLE_RIO;
        let mut table = RioExtensionFunctionTable {
            cb_size: std::mem::size_of::<RioExtensionFunctionTable>() as u32,
            rio_receive: 0,
            rio_receive_ex: 0,
            rio_send: 0,
            rio_send_ex: 0,
            rio_close_completion_queue: 0,
            rio_create_completion_queue: 0,
            rio_create_request_queue: 0,
            rio_dequeue_completion: 0,
            rio_deregister_buffer: 0,
            rio_notify: 0,
            rio_register_buffer: 0,
            rio_resize_completion_queue: 0,
            rio_resize_request_queue: 0,
        };
        let mut bytes_returned: u32 = 0;
        let rc = WSAIoctl(
            sock,
            SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
            Some(&mut guid as *mut GUID as *const c_void),
            std::mem::size_of::<GUID>() as u32,
            Some(&mut table as *mut RioExtensionFunctionTable as *mut c_void),
            std::mem::size_of::<RioExtensionFunctionTable>() as u32,
            &mut bytes_returned,
            None,
            None,
        );
        let _ = closesocket(sock);
        if rc == 0 && table.rio_send != 0 && table.rio_receive != 0 && table.rio_register_buffer != 0
        {
            WinsockRioReport {
                available: true,
                has_send_ex: table.rio_send_ex != 0,
                has_receive_ex: table.rio_receive_ex != 0,
            }
        } else {
            WinsockRioReport::default()
        }
    }
}

/// Active I/O backend selected by [`IoRingFileReader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileIoBackend {
    /// Genuine Windows 11 `IoRing` submission/completion ring buffer.
    Win11IoRing,
    /// Portable Windows 7 SP1–Windows 10 standard synchronous fallback.
    StandardReadFile,
}

/// Batched file reader backed by Windows 11 `IoRing` when available, with automatic fallback
/// to standard `File` reads on older Windows versions.
pub struct IoRingFileReader {
    file: File,
    ring: Option<HIoRing>,
    backend: FileIoBackend,
}

impl IoRingFileReader {
    /// Opens `path` and initializes a Windows 11 `IoRing` handle when the OS supports it.
    pub fn open(path: &Path, queue_depth: u32) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("IoRingFileReader failed opening {}: {e}", path.display()))?;
        let caps = probe_ioring_capabilities();
        if caps.available {
            if let Some(api) = load_ioring_api() {
                let sq = queue_depth.clamp(8, caps.max_submission_queue.max(8));
                let cq = (sq * 2).min(caps.max_completion_queue.max(sq));
                let version = caps.max_version.min(3);
                let mut ring: HIoRing = core::ptr::null_mut();
                let hr = unsafe {
                    (api.create)(
                        version,
                        RawIoRingCreateFlags::default(),
                        sq,
                        cq,
                        &mut ring,
                    )
                };
                if hr >= 0 && !ring.is_null() {
                    return Ok(Self {
                        file,
                        ring: Some(ring),
                        backend: FileIoBackend::Win11IoRing,
                    });
                }
            }
        }
        Ok(Self {
            file,
            ring: None,
            backend: FileIoBackend::StandardReadFile,
        })
    }

    pub fn backend(&self) -> FileIoBackend {
        self.backend
    }

    /// Reads up to `buf.len()` bytes starting at `offset` using `IoRing` (or fallback `Read`).
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let (Some(ring), Some(api)) = (self.ring, load_ioring_api()) {
            let file_ref = RawIoRingHandleRef {
                kind: IORING_REF_RAW,
                handle: self.file.as_raw_handle() as usize,
            };
            let data_ref = RawIoRingBufferRef {
                kind: IORING_REF_RAW,
                address: buf.as_mut_ptr() as usize,
            };
            let to_read = buf.len().min(u32::MAX as usize) as u32;
            let hr_build = unsafe {
                (api.build_read)(ring, file_ref, data_ref, to_read, offset, 1, 0)
            };
            if hr_build >= 0 {
                let mut submitted = 0u32;
                let hr_sub = unsafe { (api.submit)(ring, 1, u32::MAX, &mut submitted) };
                if hr_sub >= 0 {
                    let mut cqe = RawIoRingCqe::default();
                    let hr_pop = unsafe { (api.pop_cqe)(ring, &mut cqe) };
                    if hr_pop >= 0 {
                        // S_OK (0) or HRESULT_FROM_WIN32(ERROR_HANDLE_EOF = 38 => 0x80070026)
                        if cqe.result_code >= 0 || cqe.result_code == 0x8007_0026u32 as i32 {
                            return Ok(cqe.information);
                        }
                    }
                }
            }
        }

        // Standard Win7 SP1+ fallback.
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Fallback seek failed: {e}"))?;
        let mut total = 0usize;
        while total < buf.len() {
            let n = self
                .file
                .read(&mut buf[total..])
                .map_err(|e| format!("Fallback read failed: {e}"))?;
            if n == 0 {
                break;
            }
            total += n;
        }
        Ok(total)
    }
}

impl Drop for IoRingFileReader {
    fn drop(&mut self) {
        if let (Some(ring), Some(api)) = (self.ring.take(), load_ioring_api()) {
            unsafe {
                let _ = (api.close)(ring);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn probe_ioring_and_rio_never_panic_and_reader_reads_exact_bytes() {
        let ioring_caps = probe_ioring_capabilities();
        let rio_caps = probe_winsock_rio();
        // Both probes are host-OS dependent, so simply assert consistency rather than requiring Win11.
        if ioring_caps.available {
            assert!(ioring_caps.max_version >= 1);
            assert!(ioring_caps.max_submission_queue > 0);
        }
        let _ = rio_caps.available;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "supercopy_ioring_{}_{nanos}.bin",
            std::process::id()
        ));
        let payload: Vec<u8> = (0..131_072u32).map(|i| ((i * 29) & 0xFF) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let mut reader = IoRingFileReader::open(&path, 16).expect("open IoRingFileReader");
        let mut slice_mid = vec![0u8; 8192];
        let n1 = reader.read_at(4096, &mut slice_mid).expect("read middle");
        assert_eq!(n1, 8192);
        assert_eq!(slice_mid.as_slice(), &payload[4096..4096 + 8192]);

        let mut tail = vec![0u8; 4096];
        let n2 = reader
            .read_at(payload.len() as u64 - 1024, &mut tail)
            .expect("read eof tail");
        assert_eq!(n2, 1024);
        assert_eq!(&tail[..1024], &payload[payload.len() - 1024..]);

        drop(reader);
        let _ = std::fs::remove_file(&path);
    }
}
