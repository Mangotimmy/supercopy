//! Native Windows FTP & FTPS client using standard sockets and Windows SSPI Schannel (secur32.dll).
//!
//! Provides passive mode FTP/FTPS streaming, directory listing (MLSD, UNIX, DOS),
//! file upload, download, directory creation/removal, deletion, and resume capabilities.
//! Meets the zero-runtime, zero-external-DLL, static-CRT invariant for Windows 7 SP1 → Windows 11.

#![allow(non_snake_case, dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::core::path_utils::to_wide;

// SSPI return status codes
const SEC_E_OK: i32 = 0;
/// `SEC_E_UNSUPPORTED_FUNCTION` (`0x80090302` as a signed HRESULT) — used as the "skip v5" sentinel
/// because the unified provider rejects `TLS_PARAMETERS` from this acquisition path.
const SEC_E_UNSUPPORTED_FUNCTION: i32 = -2146893054;
const SEC_I_CONTINUE_NEEDED: i32 = 0x00090312;
const SEC_E_INCOMPLETE_MESSAGE: i32 = -2146893032; // 0x80090318
const SEC_I_CONTEXT_EXPIRED: i32 = 0x00090317;
const SEC_I_INCOMPLETE_CREDENTIALS: i32 = 0x00090320;
const SEC_I_RENEGOTIATE: i32 = 0x00090321;

// SSPI Buffer types
const SECBUFFER_EMPTY: u32 = 0;
const SECBUFFER_DATA: u32 = 1;
const SECBUFFER_TOKEN: u32 = 2;
const SECBUFFER_EXTRA: u32 = 5;
const SECBUFFER_STREAM_TRAILER: u32 = 6;
const SECBUFFER_STREAM_HEADER: u32 = 7;
const SECBUFFER_VERSION: u32 = 0;
const SCHANNEL_SHUTDOWN: u32 = 1;

// SSPI Request flags
const ISC_REQ_SEQUENCE_DETECT: u32 = 0x00000008;
const ISC_REQ_REPLAY_DETECT: u32 = 0x00000004;
const ISC_REQ_CONFIDENTIALITY: u32 = 0x00000010;
const ISC_REQ_ALLOCATE_MEMORY: u32 = 0x00000100;
const ISC_REQ_STREAM: u32 = 0x00000400;
const ISC_REQ_EXTENDED_ERROR: u32 = 0x00004000;
const ISC_REQ_USE_SUPPLIED_CREDS: u32 = 0x00000080;
const ISC_REQ_MANUAL_CRED_VALIDATION: u32 = 0x00080000;

const SECPKG_CRED_OUTBOUND: u32 = 2;
const SECPKG_ATTR_STREAM_SIZES: u32 = 4;
/// `SECPKG_ATTR_CONNECTION_INFO` from `schannel.h` — yields the `SecPkgContext_ConnectionInfo`
/// structure, which is the only way to learn *after* the handshake which TLS version was
/// actually negotiated. That observation is what enforces a configured minimum version on the
/// `SCH_CREDENTIALS` (v5) path, where `TLS_PARAMETERS` cannot be supplied.
const SECPKG_ATTR_CONNECTION_INFO: u32 = 0x5A;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SecHandle {
    pub dwLower: usize,
    pub dwUpper: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SecBuffer {
    pub cbBuffer: u32,
    pub BufferType: u32,
    pub pvBuffer: *mut core::ffi::c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SecBufferDesc {
    pub ulVersion: u32,
    pub cBuffers: u32,
    pub pBuffers: *mut SecBuffer,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SecPkgContext_StreamSizes {
    pub cbHeader: u32,
    pub cbTrailer: u32,
    pub cbMaximumMessage: u32,
    pub cBuffers: u32,
    pub cbBlockSize: u32,
}

type FnAcquireCredentialsHandleW = unsafe extern "system" fn(
    pszPrincipal: *const u16,
    pszPackage: *const u16,
    fCredentialUse: u32,
    pvLogonID: *const core::ffi::c_void,
    pAuthData: *const core::ffi::c_void,
    pGetKeyFn: Option<unsafe extern "system" fn()>,
    pvGetKeyArgument: *const core::ffi::c_void,
    phCredential: *mut SecHandle,
    ptsExpiry: *mut i64,
) -> i32;

type FnInitializeSecurityContextW = unsafe extern "system" fn(
    phCredential: *const SecHandle,
    phContext: *const SecHandle,
    pszTargetName: *const u16,
    fContextReq: u32,
    Reserved1: u32,
    TargetDataRep: u32,
    pInput: *const SecBufferDesc,
    Reserved2: u32,
    phNewContext: *mut SecHandle,
    pOutput: *mut SecBufferDesc,
    pfContextAttr: *mut u32,
    ptsExpiry: *mut i64,
) -> i32;

type FnEncryptMessage = unsafe extern "system" fn(
    phContext: *const SecHandle,
    fQOP: u32,
    pMessage: *mut SecBufferDesc,
    MessageSeqNo: u32,
) -> i32;

type FnDecryptMessage = unsafe extern "system" fn(
    phContext: *const SecHandle,
    pMessage: *mut SecBufferDesc,
    MessageSeqNo: u32,
    pfQOP: *mut u32,
) -> i32;

type FnDeleteSecurityContext = unsafe extern "system" fn(phContext: *mut SecHandle) -> i32;
type FnFreeCredentialsHandle = unsafe extern "system" fn(phCredential: *mut SecHandle) -> i32;

type FnQueryContextAttributesW = unsafe extern "system" fn(
    phContext: *const SecHandle,
    ulAttribute: u32,
    pBuffer: *mut core::ffi::c_void,
) -> i32;

type FnApplyControlToken = unsafe extern "system" fn(
    phContext: *const SecHandle,
    pInput: *const SecBufferDesc,
) -> i32;

type FnFreeContextBuffer =
    unsafe extern "system" fn(pvContextBuffer: *mut core::ffi::c_void) -> i32;

/// Dynamically resolved Secur32 (SSPI) entry points.
#[derive(Copy, Clone)]
pub struct Secur32 {
    pub p_acquire: FnAcquireCredentialsHandleW,
    pub p_init_ctx: FnInitializeSecurityContextW,
    pub p_encrypt: FnEncryptMessage,
    pub p_decrypt: FnDecryptMessage,
    pub p_delete_ctx: FnDeleteSecurityContext,
    pub p_free_cred: FnFreeCredentialsHandle,
    pub p_query_attrs: FnQueryContextAttributesW,
    pub p_apply_control_token: FnApplyControlToken,
    pub p_free_context_buffer: FnFreeContextBuffer,
}

impl Secur32 {
    pub fn load() -> Result<Self, String> {
        static CACHE: std::sync::OnceLock<Result<Secur32, String>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                let name = to_wide("secur32.dll");
                let module = unsafe { LoadLibraryW(PCWSTR::from_raw(name.as_ptr())) }
                    .map_err(|e| format!("Failed to load secur32.dll: {}", e))?;

                unsafe {
                    macro_rules! get_proc {
                        ($name:expr, $ty:ty) => {
                            match GetProcAddress(module, windows::core::s!($name)) {
                                Some(f) => core::mem::transmute::<_, $ty>(f),
                                None => {
                                    return Err(format!(
                                        "Missing entry point in secur32.dll: {}",
                                        $name
                                    ))
                                }
                            }
                        };
                    }

                    Ok(Self {
                        p_acquire: get_proc!("AcquireCredentialsHandleW", FnAcquireCredentialsHandleW),
                        p_init_ctx: get_proc!("InitializeSecurityContextW", FnInitializeSecurityContextW),
                        p_encrypt: get_proc!("EncryptMessage", FnEncryptMessage),
                        p_decrypt: get_proc!("DecryptMessage", FnDecryptMessage),
                        p_delete_ctx: get_proc!("DeleteSecurityContext", FnDeleteSecurityContext),
                        p_free_cred: get_proc!("FreeCredentialsHandle", FnFreeCredentialsHandle),
                        p_query_attrs: get_proc!("QueryContextAttributesW", FnQueryContextAttributesW),
                        p_apply_control_token: get_proc!("ApplyControlToken", FnApplyControlToken),
                        p_free_context_buffer: get_proc!("FreeContextBuffer", FnFreeContextBuffer),
                    })
                }
            })
            .clone()
    }
}

/// `SecPkgContext_ConnectionInfo` from `schannel.h`: the protocol/cipher actually negotiated by
/// the finished handshake. Filled by `QueryContextAttributesW(SECPKG_ATTR_CONNECTION_INFO)`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SecPkgContext_ConnectionInfo {
    /// One of the `SP_PROT_*` values (e.g. `SP_PROT_TLS1_2_CLIENT` for TLS 1.2).
    pub dwProtocol: u32,
    pub aiCipher: u32,
    pub dwCipherStrength: u32,
    pub aiHash: u32,
    pub dwHashStrength: u32,
    pub aiExch: u32,
    pub dwExchStrength: u32,
}

/// TLS version numbering used across this module: 10 = TLS 1.0 … 13 = TLS 1.3, 0 = unknown.
pub type TlsVersionNumber = u8;

/// Maps an `SP_PROT_*` protocol bit reported by Schannel to a [`TlsVersionNumber`].
///
/// The value returned by `SecPkgContext_ConnectionInfo::dwProtocol` is one of the same
/// `SP_PROT_*` constants that `SCHANNEL_CRED::grbitProtocol` accepts, so the highest bit wins.
/// Anything that is not a TLS 1.0+ bit (SSL 3, zero, garbage) maps to `0` = unknown/legacy.
pub fn tls_version_from_protocol_bits(bits: u32) -> TlsVersionNumber {
    if bits & SP_PROT_TLS1_3_CLIENT != 0 {
        13
    } else if bits & SP_PROT_TLS1_2_CLIENT != 0 {
        12
    } else if bits & SP_PROT_TLS1_1_CLIENT != 0 {
        11
    } else if bits & SP_PROT_TLS1_0_CLIENT != 0 {
        10
    } else {
        0
    }
}

/// Human-readable label for a [`TlsVersionNumber`]. Contains no secrets; safe for logs and UI.
pub fn format_tls_version(version: TlsVersionNumber) -> String {
    match version {
        13 => "TLS 1.3".to_string(),
        12 => "TLS 1.2".to_string(),
        11 => "TLS 1.1".to_string(),
        10 => "TLS 1.0".to_string(),
        _ => "未知/舊版 TLS (unknown/legacy TLS)".to_string(),
    }
}

/// Enforces the site's minimum TLS version against the version Schannel *actually negotiated*.
///
/// This is the "enforcement by observation" half of the fix for the FTP/FTPS minimum-TLS
/// limitation (`docs/function.md` §7): the unified `SCH_CREDENTIALS` (v5) provider refuses
/// `TLS_PARAMETERS` from a plain outbound credential acquisition
/// (`SEC_E_UNSUPPORTED_FUNCTION`), so the minimum cannot be pushed into the credential there.
/// Instead the handshake completes, `SECPKG_ATTR_CONNECTION_INFO` is queried, and a connection
/// that came up below the configured minimum is torn down **before** the FTP `USER`/`PASS`
/// exchange or any data channel — so credentials are never sent over a too-weak link.
///
/// `negotiated_bits` is `None` when the query failed. Failing closed when a real minimum
/// (`> TLS 1.0`) was configured is deliberate: an unverifiable floor must not be reported as
/// satisfied. When the configured minimum is TLS 1.0 there is nothing to enforce, so an
/// unreadable protocol value is accepted (and reported as version `0`).
pub fn enforce_tls_minimum(
    negotiated_bits: Option<u32>,
    range: TlsRange,
) -> Result<TlsVersionNumber, String> {
    let required = range.min_version();
    let negotiated = negotiated_bits.map(tls_version_from_protocol_bits);

    match negotiated {
        // A real TLS version at or above the configured minimum.
        Some(version) if version >= required && version != 0 => Ok(version),
        // SSL 3 (or anything older) is never an acceptable TLS session, whatever the minimum.
        Some(version) => {
            let negotiated_label = if version == 0 {
                "SSL 3 或更舊版本 (SSL 3 or older)".to_string()
            } else {
                format_tls_version(version)
            };
            let message = format!(
                "TLS 版本低於站台設定的最低版本：伺服器協商為 {}，但此站台要求最低 {}。連線已在傳送帳號或任何資料之前中止。\n\
                 (TLS version below the configured minimum: the server negotiated {}, but this site requires at least {}. The connection was refused before authentication.)",
                negotiated_label,
                format_tls_version(required),
                negotiated_label,
                format_tls_version(required)
            );
            crate::platform::console::log_event("FTP-ERROR", &message);
            Err(message)
        }
        // The version could not be observed. Nothing to enforce when the minimum is TLS 1.0;
        // otherwise fail closed rather than reporting an unverifiable floor as satisfied.
        None if required <= 10 => Ok(0),
        None => {
            let message = format!(
                "無法確認 TLS 協商版本 (SECPKG_ATTR_CONNECTION_INFO 查詢失敗)，因此無法保證符合站台要求的最低版本 {}。連線已在傳送帳號或任何資料之前中止。\n\
                 (The negotiated TLS version could not be determined, so the configured minimum {} cannot be verified. The connection was refused before authentication.)",
                format_tls_version(required),
                format_tls_version(required)
            );
            crate::platform::console::log_event("FTP-ERROR", &message);
            Err(message)
        }
    }
}

/// Enforces the site's whole TLS range against the version Schannel *actually negotiated*.
///
/// The minimum half is [`enforce_tls_minimum`]. The maximum half is defence in depth for the
/// legacy exact-mask path: when a site caps TLS at 1.2 the credential is acquired with an exact
/// `SCHANNEL_CRED::grbitProtocol` mask, so Schannel itself never offers 1.3 — but a credential
/// acquisition that had to fall back to platform defaults must not silently negotiate above the
/// cap either. A negotiated version above `range.max_version()` is therefore refused, still
/// before USER/PASS or any data channel.
pub fn enforce_tls_range(
    negotiated_bits: Option<u32>,
    range: TlsRange,
) -> Result<TlsVersionNumber, String> {
    let version = enforce_tls_minimum(negotiated_bits, range)?;
    if version != 0 && version > range.max_version() {
        let message = format!(
            "TLS 版本高於站台設定的最高版本：伺服器協商為 {}，但此站台上限為 {}。連線已在傳送帳號或任何資料之前中止。\n\
             (TLS version above the configured maximum: the server negotiated {}, but this site is capped at {}. The connection was refused before authentication.)",
            format_tls_version(version),
            format_tls_version(range.max_version()),
            format_tls_version(version),
            format_tls_version(range.max_version())
        );
        crate::platform::console::log_event("FTP-ERROR", &message);
        return Err(message);
    }
    Ok(version)
}

/// Serial number source for [`SharedTlsCredential`] handles (diagnostics and tests only).
static NEXT_TLS_CREDENTIAL_SERIAL: AtomicU64 = AtomicU64::new(1);

/// A Schannel **client credential** that can be shared by the FTPS control channel and its data
/// channels.
///
/// Schannel keeps its TLS session cache — the state that enables session resumption — *per
/// credential handle*. Handing the control connection's credential to the data-channel
/// handshake is therefore what makes FTPS TLS session reuse work (servers such as vsftpd with
/// `require_ssl_reuse=YES` reject a data connection that performs an independent full
/// handshake). Acquiring a fresh credential per channel (the previous behaviour) always did a
/// full handshake and was refused by those servers.
///
/// The handle is reference-counted: `FreeCredentialsHandle` runs exactly once, when the last
/// stream using it is dropped.
pub struct TlsCredentialInner {
    secur: Secur32,
    handle: SecHandle,
    serial: u64,
    accept_untrusted_certs: bool,
    range: TlsRange,
    /// Number of TLS handshakes performed with this credential (test/telemetry seam: it proves a
    /// data channel really reused the control connection's credential).
    handshakes: AtomicUsize,
}

impl Drop for TlsCredentialInner {
    fn drop(&mut self) {
        unsafe {
            (self.secur.p_free_cred)(&mut self.handle);
        }
    }
}

/// Reference-counted Schannel client credential. See [`TlsCredentialInner`].
#[derive(Clone)]
pub struct SharedTlsCredential(Arc<TlsCredentialInner>);

impl SharedTlsCredential {
    /// Acquires a client credential for `range`.
    ///
    /// * `SCH_CREDENTIALS` (v5) is tried first because only it can negotiate TLS 1.3, but it is
    ///   acquired *without* `TLS_PARAMETERS` — the unified provider rejects them from this
    ///   acquisition path (`SEC_E_UNSUPPORTED_FUNCTION`, documented in `docs/function.md` §7).
    ///   [`enforce_tls_minimum`].
    /// * When the site caps the maximum at TLS 1.2 the legacy `SCHANNEL_CRED` (v4) path is used
    ///   with an exact `grbitProtocol` mask, so the whole range is enforced by Schannel itself.
    pub fn acquire(accept_untrusted_certs: bool, range: TlsRange) -> Result<Self, String> {
        let secur = Secur32::load()?;
        let mut handle = SecHandle::default();

        let mut flags = SCH_CRED_NO_DEFAULT_CREDS;
        if accept_untrusted_certs {
            flags |= SCH_CRED_MANUAL_CRED_VALIDATION
                | SCH_CRED_IGNORE_NO_REVOCATION_CHECK
                | SCH_CRED_IGNORE_REVOCATION_OFFLINE;
        }

        let force_legacy_path = uses_legacy_protocol_mask(range);

        let mut v5_cred = SchCredentials {
            dwVersion: SCH_CREDENTIALS_VERSION,
            dwCredFormat: 0,
            cCreds: 0,
            paCred: std::ptr::null_mut(),
            hRootStore: std::ptr::null_mut(),
            cMappers: 0,
            aphMappers: std::ptr::null_mut(),
            dwSessionLifespan: 0,
            dwFlags: flags,
            cTlsParameters: 0,
            pTlsParameters: std::ptr::null_mut(),
        };

        let package = to_wide("Microsoft Unified Security Protocol Provider");
        let mut status = if force_legacy_path {
            // Sentinel: skip the v5 attempt so the v4 block below runs and applies the range.
            SEC_E_UNSUPPORTED_FUNCTION
        } else {
            unsafe {
                (secur.p_acquire)(
                    std::ptr::null(),
                    package.as_ptr(),
                    SECPKG_CRED_OUTBOUND,
                    std::ptr::null(),
                    &mut v5_cred as *mut _ as *mut std::ffi::c_void,
                    None,
                    std::ptr::null(),
                    &mut handle,
                    std::ptr::null_mut(),
                )
            }
        };

        if status != SEC_E_OK {
            // Fallback to SCHANNEL_CRED (version 4) for Windows 7 / 8 / 8.1, and for sites that
            // cap the maximum at TLS 1.2 (exact protocol mask).
            let mut cred_data = SchannelCred {
                dwVersion: SCHANNEL_CRED_VERSION,
                cCreds: 0,
                paCred: std::ptr::null_mut(),
                hRootStore: std::ptr::null_mut(),
                cMappers: 0,
                aphMappers: std::ptr::null_mut(),
                cSupportedAlgos: 0,
                palgSupportedAlgos: std::ptr::null_mut(),
                grbitProtocol: range.allowed_mask(),
                dwMinimumCipherStrength: 0,
                dwMaximumCipherStrength: 0,
                dwSessionLifespan: 0,
                dwFlags: flags,
                dwCredFormat: 0,
            };

            let pkg_fallback = to_wide("Schannel");
            status = unsafe {
                (secur.p_acquire)(
                    std::ptr::null(),
                    pkg_fallback.as_ptr(),
                    SECPKG_CRED_OUTBOUND,
                    std::ptr::null(),
                    &mut cred_data as *mut _ as *mut std::ffi::c_void,
                    None,
                    std::ptr::null(),
                    &mut handle,
                    std::ptr::null_mut(),
                )
            };
            if status != SEC_E_OK {
                if force_legacy_path {
                    // The site capped TLS below 1.3, so the exact protocol mask is the contract.
                    // Falling back to a null-auth-data credential would silently use the platform
                    // default range (TLS 1.3 included), so refuse instead of exceeding the cap.
                    return Err(format!(
                        "無法建立符合站台 TLS 版本上限的 Schannel 認證 (could not acquire a Schannel credential that honours the site's TLS maximum)。\n\
                         為避免以超出上限的 TLS 版本連線，連線已中止 (the connection was refused rather than negotiating above the configured maximum)。\n\
                         {}",
                        format_sspi_error(status, accept_untrusted_certs)
                    ));
                }
                // Final fallback with null auth data (platform default range) for legacy systems.
                status = unsafe {
                    (secur.p_acquire)(
                        std::ptr::null(),
                        pkg_fallback.as_ptr(),
                        SECPKG_CRED_OUTBOUND,
                        std::ptr::null(),
                        std::ptr::null(),
                        None,
                        std::ptr::null(),
                        &mut handle,
                        std::ptr::null_mut(),
                    )
                };
                if status != SEC_E_OK {
                    return Err(format_sspi_error(status, accept_untrusted_certs));
                }
            }
        }

        Ok(Self(Arc::new(TlsCredentialInner {
            secur,
            handle,
            serial: NEXT_TLS_CREDENTIAL_SERIAL.fetch_add(1, Ordering::SeqCst),
            accept_untrusted_certs,
            range,
            handshakes: AtomicUsize::new(0),
        })))
    }

    /// Stable identifier for this credential handle (diagnostics only, never a secret).
    pub fn id(&self) -> u64 {
        self.0.serial
    }

    /// True when both handles refer to the *same* underlying Schannel credential — i.e. the
    /// second stream can resume the first stream's TLS session.
    pub fn shares_handle_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Number of TLS handshakes performed with this credential so far.
    pub fn handshake_count(&self) -> usize {
        self.0.handshakes.load(Ordering::SeqCst)
    }

    /// Number of live references (control stream + data streams + caller clones).
    pub fn ref_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Records that a handshake used this credential.
    fn note_handshake(&self) {
        self.0.handshakes.fetch_add(1, Ordering::SeqCst);
    }

    fn handle(&self) -> &SecHandle {
        &self.0.handle
    }

    fn secur(&self) -> Secur32 {
        self.0.secur
    }

    fn accept_untrusted_certs(&self) -> bool {
        self.0.accept_untrusted_certs
    }

    fn range(&self) -> TlsRange {
        self.0.range
    }
}

/// True when the configured maximum forces the legacy `SCHANNEL_CRED` exact-mask path
/// (maximum TLS 1.2 or lower). The v5 path is kept for TLS 1.3-capable sites.
pub fn uses_legacy_protocol_mask(range: TlsRange) -> bool {
    range.max_version() < 13
}

/// What a PROT P data-channel handshake should do with the control connection's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataTlsPlan {
    /// Reuse the control connection's Schannel credential so the data channel can resume the
    /// control channel's TLS session (FTPS "TLS session reuse").
    ReuseControlCredential,
    /// Acquire a fresh credential: an independent full handshake with no resumption. This is the
    /// pre-fix behaviour and is what reuse-requiring servers reject.
    FreshCredential,
}

/// Decides how the data channel authenticates, given the control channel's credential (None for
/// plain FTP) and the site's `reuse_tls_session` setting.
pub fn plan_data_tls(
    control_credential: Option<&SharedTlsCredential>,
    reuse_tls_session: bool,
) -> DataTlsPlan {
    match (control_credential, reuse_tls_session) {
        (Some(_), true) => DataTlsPlan::ReuseControlCredential,
        _ => DataTlsPlan::FreshCredential,
    }
}

/// Wraps a data-channel TLS handshake failure with the session-reuse explanation.
///
/// Some FTPS servers (vsftpd `require_ssl_reuse=YES`, ProFTPD with session reuse enforced) reject
/// a data connection whose TLS session does not match the control connection's. Schannel does not
/// expose a "did this handshake resume?" flag, so the only honest signal is the handshake failing
/// while reuse was requested. The message names the setting the user can change; it carries no
/// host credentials.
pub fn data_channel_tls_error(error: &str, reuse_enabled: bool) -> String {
    if reuse_enabled {
        format!(
            "資料通道 TLS 握手失敗 (data-channel TLS handshake failed)。\n\
             此伺服器可能要求 TLS 工作階段重用 (TLS session reuse)：SuperCopy 已重用控制連線的 Schannel 認證與工作階段快取，但伺服器仍拒絕。\n\
             請確認伺服器允許工作階段重用，或改用 FTPS 顯式模式 (Explicit FTPS, port 21)。\n\
             原始錯誤 (original error): {}",
            error
        )
    } else {
        format!(
            "資料通道 TLS 握手失敗 (data-channel TLS handshake failed)。\n\
             站台設定已停用「重複使用 TLS 工作階段」；若伺服器要求工作階段重用，請在站台進階設定中啟用該選項。\n\
             原始錯誤 (original error): {}",
            error
        )
    }
}

#[repr(C)]
struct SchCredentials {
    dwVersion: u32,
    dwCredFormat: u32,
    cCreds: u32,
    paCred: *mut std::ffi::c_void,
    hRootStore: *mut std::ffi::c_void,
    cMappers: u32,
    aphMappers: *mut std::ffi::c_void,
    dwSessionLifespan: u32,
    dwFlags: u32,
    cTlsParameters: u32,
    pTlsParameters: *mut std::ffi::c_void,
}

const SCH_CREDENTIALS_VERSION: u32 = 5;

/// `TLS_PARAMETERS` from `schannel.h`: the v5 way to disable protocol versions.
#[repr(C)]
struct TlsParameters {
    grbitDisabledProtocols: u32,
    cAlpnProtocols: u32,
    paAlpnProtocols: *mut std::ffi::c_void,
}

#[repr(C)]
struct SchannelCred {
    dwVersion: u32,
    cCreds: u32,
    paCred: *mut std::ffi::c_void,
    hRootStore: *mut std::ffi::c_void,
    cMappers: u32,
    aphMappers: *mut std::ffi::c_void,
    cSupportedAlgos: u32,
    palgSupportedAlgos: *mut std::ffi::c_void,
    grbitProtocol: u32,
    dwMinimumCipherStrength: u32,
    dwMaximumCipherStrength: u32,
    dwSessionLifespan: u32,
    dwFlags: u32,
    dwCredFormat: u32,
}

const SCHANNEL_CRED_VERSION: u32 = 4;
const SP_PROT_SSL3_CLIENT: u32 = 0x00000020;
const SP_PROT_TLS1_0_CLIENT: u32 = 0x00000080;
const SP_PROT_TLS1_1_CLIENT: u32 = 0x00000200;
const SP_PROT_TLS1_2_CLIENT: u32 = 0x00000800;
const SP_PROT_TLS1_3_CLIENT: u32 = 0x00002000;

const SCH_CRED_NO_DEFAULT_CREDS: u32 = 0x00000010;
const SCH_CRED_MANUAL_CRED_VALIDATION: u32 = 0x00000008;
const SCH_CRED_IGNORE_NO_REVOCATION_CHECK: u32 = 0x00000800;
const SCH_CRED_IGNORE_REVOCATION_OFFLINE: u32 = 0x00001000;

/// Formats an SSPI / Schannel error code into a detailed, human-readable bilingual diagnostic message.
pub fn format_sspi_error(status: i32, accept_untrusted_certs: bool) -> String {
    let code_u32 = status as u32;
    match code_u32 {
        0x80090308 => format!(
            "TLS 握手權杖無效 (0x80090308 / SEC_E_INVALID_TOKEN)\n\n\
            【可能原因】：伺服器回傳之 TLS 握手封包順序不符、或目標主機名稱與通訊端協定狀態不一致。\n\
            【解決建議】：\n\
            1. 請確認伺服器是否開啟 FTPS (顯式/隱式 TLS)。\n\
            2. 請檢查連接埠是否正確 (標準顯式 FTPS 為埠 21，隱式 FTPS 為埠 990)。\n\
            3. 若伺服器為自簽憑證，請勾選「接受自簽/不受信任憑證」。\n\
            (SSPI error: 0x80090308: Invalid token supplied to security context)"
        ),
        0x80090325 => format!(
            "TLS 憑證根授權單位不受信任 (0x80090325 / SEC_E_UNTRUSTED_ROOT)\n\n\
            【可能原因】：遠端伺服器使用的是自簽憑證 (Self-signed Certificate) 或私有 CA 發行之憑證，Windows 系統信任清單尚未收錄。\n\
            【解決建議】：\n\
            請在 FTP 站點設定中勾選「接受自簽/不受信任憑證 (Accept Untrusted Certs)」核取方塊後再次連線。\n\
            (SSPI error: 0x80090325: Untrusted root certificate authority)"
        ),
        0x80090327 => format!(
            "TLS 憑證無法識別 (0x80090327 / SEC_E_CERT_UNKNOWN)\n\n\
            【可能原因】：遠端伺服器憑證格式特殊或簽署鏈結無法識別。\n\
            【解決建議】：請在站點設定中勾選「接受自簽/不受信任憑證」。\n\
            (SSPI error: 0x80090327: Unknown certificate)"
        ),
        0x80090322 => format!(
            "TLS 伺服器主機名稱不符 (0x80090322 / SEC_E_WRONG_PRINCIPAL)\n\n\
            【可能原因】：您目前連線使用的位址 (例如 IP) 與伺服器憑證內的網域名稱 (CN / SAN) 不一致。\n\
            【解決建議】：\n\
            1. 若使用 IP 連線，請勾選「接受自簽/不受信任憑證」以略過名稱比對。\n\
            2. 或改用伺服器憑證所屬的完整網域名稱 (FQDN) 進行連線。\n\
            (SSPI error: 0x80090322: The target principal name is incorrect)"
        ),
        0x80090328 => format!(
            "TLS 憑證已過期 (0x80090328 / SEC_E_CERT_EXPIRED)\n\n\
            【可能原因】：伺服器憑證有效期限已過，或您本機電腦的系統日期/時間不正確。\n\
            【解決建議】：\n\
            1. 請檢查 Windows 系統時鐘與時區是否正確。\n\
            2. 若伺服器憑證確已過期，請勾選「接受自簽/不受信任憑證」略過檢查。\n\
            (SSPI error: 0x80090328: Certificate has expired)"
        ),
        0x80090326 => format!(
            "TLS 封包格式錯誤 (0x80090326 / SEC_E_ILLEGAL_MESSAGE)\n\n\
            【可能原因】：伺服器傳送了非標準或格式錯誤的 TLS 握手封包，可能由於防毒軟體或網路閘道攔截篡改。\n\
            【解決建議】：請確認伺服器支援 TLS 1.2 或 TLS 1.3，或暫時關閉中間網路過濾代理。\n\
            (SSPI error: 0x80090326: Received an illegal or malformed message)"
        ),
        0x80090331 => format!(
            "TLS 加密套件不相容 (0x80090331 / SEC_E_ALGORITHM_MISMATCH)\n\n\
            【可能原因】：用戶端與伺服器之間沒有共通支援的加密演算法或 TLS 版本。\n\
            【解決建議】：請確認伺服器端已啟用 TLS 1.2 或 TLS 1.3 加密通訊協定。\n\
            (SSPI error: 0x80090331: No common cipher suite or algorithm mismatch)"
        ),
        0x80090320 => format!(
            "伺服器要求用戶端憑證 (0x80090320 / SEC_I_INCOMPLETE_CREDENTIALS)\n\n\
            【可能原因】：伺服器設定了雙向 TLS 認證 (mTLS)，要求用戶端提供個人身分憑證。\n\
            (SSPI error: 0x80090320: Server requested client certificate authentication)"
        ),
        0x80092010 => format!(
            "TLS 憑證已被撤銷 (0x80092010 / CRYPT_E_REVOKED)\n\n\
            【可能原因】：伺服器憑證已被憑證授權單位 (CA) 撤銷，可能存在安全性風險。\n\
            (SSPI error: 0x80092010: The certificate has been revoked)"
        ),
        0x80092013 => format!(
            "無法驗證憑證撤銷清單 (0x80092013 / CRYPT_E_REVOCATION_OFFLINE)\n\n\
            【可能原因】：連線端無法連上 CRL 或 OCSP 伺服器檢查憑證有效性。\n\
            【解決建議】：請勾選「接受自簽/不受信任憑證」略過離線撤銷檢查。\n\
            (SSPI error: 0x80092013: The revocation function was unable to check revocation)"
        ),
        _ => {
            let hint = if !accept_untrusted_certs {
                "\n\n【排查建議】：若伺服器使用自簽憑證或私有憑證，請勾選「接受自簽/不受信任憑證」以繼續連線。"
            } else {
                ""
            };
            format!("TLS 握手失敗 (SSPI 錯誤代碼: 0x{:08X}){}", code_u32, hint)
        }
    }
}

/// Formats a network / Winsock error into a detailed, human-readable bilingual diagnostic message.
pub fn format_network_error(e: &std::io::Error) -> String {
    if let Some(code) = e.raw_os_error() {
        match code {
            10061 => format!(
                "連線被拒絕 (Winsock: 10061 / WSAECONNREFUSED)\n\n\
                【可能原因】：目標伺服器未在指定的連接埠上執行 FTP 服務，或本機/遠端防火牆封鎖了連線。\n\
                【解決建議】：\n\
                1. 請確認伺服器 IP/主機名稱與連接埠是否正確。\n\
                2. 請確認伺服器端的 FTP 服務是否正常運作中。\n\
                3. 請檢查 Windows 防火牆或路由器轉發設定。"
            ),
            10060 => format!(
                "連線逾時 (Winsock: 10060 / WSAETIMEDOUT)\n\n\
                【可能原因】：無法在時限內連接到目標主機，可能主機離線、路由不可達或防火牆封鎖。\n\
                【解決建議】：\n\
                1. 請檢查網路連線或 VPN/Tailscale 虛擬區域網路連線狀態。\n\
                2. 請使用 ping 測試主機 IP 是否可達。"
            ),
            10065 => format!(
                "主機不可達 (Winsock: 10065 / WSAEHOSTUNREACH)\n\n\
                【可能原因】：網路路由器找不到前往目標 IP 的路徑。\n\
                【解決建議】：請檢查網路設定、網關或 VPN 連線。"
            ),
            10054 => format!(
                "連線被遠端伺服器重設中斷 (Winsock: 10054 / WSAECONNRESET)\n\n\
                【可能原因】：遠端伺服器主動中斷了 TCP 連線，通常因連線逾時、連線數超額或 TLS 協商被伺服器阻擋。\n\
                【解決建議】：請稍後重試，或確認 FTP 伺服器允許的連線限制。"
            ),
            10051 => format!(
                "網路不可達 (Winsock: 10051 / WSAENETUNREACH)\n\n\
                【可能原因】：目前電腦沒有可用的外部網路連線。"
            ),
            10013 => format!(
                "通訊埠存取權限不足 (Winsock: 10013 / WSAEACCES)\n\n\
                【可能原因】：本機安全性原則或防毒軟體封鎖了該網路通訊埠的存取。"
            ),
            _ => format!("網路通訊錯誤 (Winsock 代碼: {}): {}", code, e),
        }
    } else {
        format!("網路錯誤: {}", e)
    }
}

/// Formats an FTP authentication or protocol error into a clear, actionable diagnostic message.
pub fn format_ftp_auth_error(code: u32, resp: &str, user: &str) -> String {
    match code {
        530 => format!(
            "FTP 登入失敗 (狀態碼: 530 User cannot log in)\n\n\
            【伺服器回應】：{}\n\n\
            【可能原因】：\n\
            1. 使用者名稱 '{}' 或密碼輸入錯誤。\n\
            2. 該帳號在 FTP 伺服器上已被停用或缺乏登入權限。\n\
            3. 伺服器不允許匿名 (anonymous) 登入。\n\n\
            【解決建議】：請確認使用者名稱與密碼是否正確，並注意英文字母大小寫。",
            resp.trim(),
            user
        ),
        534 => format!(
            "伺服器要求強制安全連線 (狀態碼: 534 Policy requires SSL)\n\n\
            【伺服器回應】：{}\n\n\
            【解決建議】：該 FTP 伺服器拒絕明文傳輸，請在協定下拉選單選擇「FTPS (Explicit TLS)」並勾選 SSL。",
            resp.trim()
        ),
        550 => format!(
            "檔案或目錄存取權限不足 (狀態碼: 550 Permission denied)\n\n\
            【伺服器回應】：{}\n\n\
            【可能原因】：路徑不存在或目前帳號缺乏讀取/寫入權限。",
            resp.trim()
        ),
        421 => format!(
            "FTP 服務目前不可用 (狀態碼: 421 Service not available)\n\n\
            【伺服器回應】：{}\n\n\
            【可能原因】：伺服器連線數已滿，或已達到同時連線上限。",
            resp.trim()
        ),
        _ => format!("FTP 伺服器回應錯誤 (代碼: {}): {}", code, resp.trim()),
    }
}

/// Native Windows SSPI Schannel TLS stream over a `TcpStream`.
///
/// The stream owns a *shared* credential handle ([`SharedTlsCredential`]) rather than a private
/// one: the FTPS control connection hands the same handle to its data channels so Schannel can
/// resume the control channel's TLS session ("TLS session reuse").
pub struct SchannelStream {
    stream: TcpStream,
    secur: Secur32,
    credential: SharedTlsCredential,
    ctx_handle: SecHandle,
    stream_sizes: SecPkgContext_StreamSizes,
    /// TLS version Schannel reported after the handshake (0 = unknown).
    negotiated_version: TlsVersionNumber,
    incoming_decrypted: Vec<u8>,
    incoming_encrypted: Vec<u8>,
}

impl SchannelStream {
    /// Performs a TLS handshake over `stream` to `host` with a freshly acquired credential.
    ///
    /// Use [`SchannelStream::connect_with_credential`] to reuse an existing credential (and its
    /// TLS session cache).
    pub fn connect(
        stream: TcpStream,
        host: &str,
        accept_untrusted_certs: bool,
        tls_range: TlsRange,
    ) -> Result<Self, String> {
        let credential = SharedTlsCredential::acquire(accept_untrusted_certs, tls_range)?;
        Self::connect_with_credential(stream, host, credential, tls_range)
    }

    /// Performs a TLS handshake over `stream` to `host` using `credential`.
    ///
    /// `tls_range` is enforced *after* the handshake via [`enforce_tls_range`]: the minimum
    /// cannot be pushed into the v5 credential, so a handshake that comes up outside the
    /// configured range is torn down before this function returns — before any FTP command,
    /// credential or data channel can follow it.
    pub fn connect_with_credential(
        mut stream: TcpStream,
        host: &str,
        credential: SharedTlsCredential,
        tls_range: TlsRange,
    ) -> Result<Self, String> {
        let secur = credential.secur();
        let accept_untrusted_certs = credential.accept_untrusted_certs();

        let wide_host = to_wide(host);
        let mut out_token = vec![0u8; 16384];
        let mut out_sec_buf = SecBuffer {
            cbBuffer: out_token.len() as u32,
            BufferType: SECBUFFER_TOKEN,
            pvBuffer: out_token.as_mut_ptr() as *mut _,
        };
        let mut out_desc = SecBufferDesc {
            ulVersion: SECBUFFER_VERSION,
            cBuffers: 1,
            pBuffers: &mut out_sec_buf,
        };

        let mut req_flags = ISC_REQ_SEQUENCE_DETECT
            | ISC_REQ_REPLAY_DETECT
            | ISC_REQ_CONFIDENTIALITY
            | ISC_REQ_STREAM
            | ISC_REQ_EXTENDED_ERROR
            | ISC_REQ_USE_SUPPLIED_CREDS;

        if accept_untrusted_certs {
            req_flags |= ISC_REQ_MANUAL_CRED_VALIDATION;
        }

        let mut ctx_handle = SecHandle::default();
        let mut ctx_attrs = 0u32;

        let status = unsafe {
            (secur.p_init_ctx)(
                credential.handle(),
                std::ptr::null(),
                wide_host.as_ptr(),
                req_flags,
                0,
                0,
                std::ptr::null(),
                0,
                &mut ctx_handle,
                &mut out_desc,
                &mut ctx_attrs,
                std::ptr::null_mut(),
            )
        };

        if status != SEC_I_CONTINUE_NEEDED && status != SEC_E_OK {
            return Err(format_sspi_error(status, accept_untrusted_certs));
        }

        if out_sec_buf.cbBuffer > 0 {
            stream
                .write_all(&out_token[..out_sec_buf.cbBuffer as usize])
                .map_err(|e| format_network_error(&e))?;
            stream.flush().ok();
        }

        let mut in_buffer = Vec::new();
        loop {
            if in_buffer.is_empty() {
                let mut chunk = [0u8; 4096];
                let n = stream
                    .read(&mut chunk)
                    .map_err(|e| format!("TLS 握手讀取失敗: {}", format_network_error(&e)))?;
                if n == 0 {
                    unsafe {
                        (secur.p_delete_ctx)(&mut ctx_handle);
                    }
                    return Err("遠端伺服器在 TLS 握手過程中關閉了連線 (Connection closed by server during TLS handshake)".to_string());
                }
                in_buffer.extend_from_slice(&chunk[..n]);
            }

            let mut in_sec_bufs = [
                SecBuffer {
                    cbBuffer: in_buffer.len() as u32,
                    BufferType: SECBUFFER_TOKEN,
                    pvBuffer: in_buffer.as_mut_ptr() as *mut _,
                },
                SecBuffer {
                    cbBuffer: 0,
                    BufferType: SECBUFFER_EMPTY,
                    pvBuffer: std::ptr::null_mut(),
                },
            ];
            let in_desc = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 2,
                pBuffers: in_sec_bufs.as_mut_ptr(),
            };

            let mut out_token = vec![0u8; 16384];
            let mut out_sec_buf = SecBuffer {
                cbBuffer: out_token.len() as u32,
                BufferType: SECBUFFER_TOKEN,
                pvBuffer: out_token.as_mut_ptr() as *mut _,
            };
            let mut out_desc = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 1,
                pBuffers: &mut out_sec_buf,
            };

            let mut status = unsafe {
                (secur.p_init_ctx)(
                    credential.handle(),
                    &ctx_handle,
                    std::ptr::null(), // MUST be NULL on all subsequent calls per MSDN
                    req_flags,
                    0,
                    0,
                    &in_desc,
                    0,
                    &mut ctx_handle,
                    &mut out_desc,
                    &mut ctx_attrs,
                    std::ptr::null_mut(),
                )
            };

            if status == SEC_I_INCOMPLETE_CREDENTIALS {
                // Server requested client certificate; respond without a client certificate (anonymous)
                let mut out_token_no_cert = vec![0u8; 16384];
                let mut out_sec_buf_no_cert = SecBuffer {
                    cbBuffer: out_token_no_cert.len() as u32,
                    BufferType: SECBUFFER_TOKEN,
                    pvBuffer: out_token_no_cert.as_mut_ptr() as *mut _,
                };
                let mut out_desc_no_cert = SecBufferDesc {
                    ulVersion: SECBUFFER_VERSION,
                    cBuffers: 1,
                    pBuffers: &mut out_sec_buf_no_cert,
                };
                status = unsafe {
                    (secur.p_init_ctx)(
                        credential.handle(),
                        &ctx_handle,
                        std::ptr::null(),
                        req_flags,
                        0,
                        0,
                        std::ptr::null(),
                        0,
                        &mut ctx_handle,
                        &mut out_desc_no_cert,
                        &mut ctx_attrs,
                        std::ptr::null_mut(),
                    )
                };
                if out_sec_buf_no_cert.cbBuffer > 0 {
                    stream
                        .write_all(&out_token_no_cert[..out_sec_buf_no_cert.cbBuffer as usize])
                        .map_err(|e| format!("TLS 握手回應傳送失敗: {}", format_network_error(&e)))?;
                    stream.flush().ok();
                }
            }

            if status == SEC_E_INCOMPLETE_MESSAGE {
                let mut chunk = [0u8; 4096];
                let n = stream
                    .read(&mut chunk)
                    .map_err(|e| format!("TLS 握手讀取失敗: {}", format_network_error(&e)))?;
                if n == 0 {
                    unsafe {
                        (secur.p_delete_ctx)(&mut ctx_handle);
                    }
                    return Err("遠端伺服器在 TLS 握手過程中關閉了連線 (Connection closed by server during TLS handshake)".to_string());
                }
                in_buffer.extend_from_slice(&chunk[..n]);
                continue;
            }

            if out_sec_buf.cbBuffer > 0 {
                stream
                    .write_all(&out_token[..out_sec_buf.cbBuffer as usize])
                    .map_err(|e| format!("TLS 握手回應傳送失敗: {}", format_network_error(&e)))?;
                stream.flush().ok();
            }

            let extra_bytes = in_sec_bufs
                .iter()
                .find(|b| (b.BufferType & 0xFF) == SECBUFFER_EXTRA)
                .map(|b| b.cbBuffer as usize)
                .unwrap_or(0);

            if status == SEC_E_OK {
                let remaining = if extra_bytes > 0 {
                    in_buffer[in_buffer.len() - extra_bytes..].to_vec()
                } else {
                    Vec::new()
                };

                let mut stream_sizes = SecPkgContext_StreamSizes::default();
                let _ = unsafe {
                    (secur.p_query_attrs)(
                        &ctx_handle,
                        SECPKG_ATTR_STREAM_SIZES,
                        &mut stream_sizes as *mut _ as *mut _,
                    )
                };

                // Enforce the configured TLS range against what was actually negotiated. The
                // handshake is already complete here, so this is the only point where the version
                // is knowable on the v5 path; refusing here means the FTP session never sends
                // USER/PASS and never opens a data channel.
                let negotiated = query_connection_info(&secur, &ctx_handle);
                let negotiated_version =
                    match enforce_tls_range(negotiated.map(|info| info.dwProtocol), tls_range) {
                        Ok(version) => version,
                        Err(message) => {
                            unsafe {
                                (secur.p_delete_ctx)(&mut ctx_handle);
                            }
                            return Err(message);
                        }
                    };

                credential.note_handshake();
                crate::platform::console::log_event(
                    "FTP",
                    &format!(
                        "TLS 握手完成：協商版本 {} (站台最低 {}；TLS 認證 #{}，第 {} 次握手)。",
                        format_tls_version(negotiated_version),
                        format_tls_version(tls_range.min_version()),
                        credential.id(),
                        credential.handshake_count()
                    ),
                );

                return Ok(SchannelStream {
                    stream,
                    secur,
                    credential,
                    ctx_handle,
                    stream_sizes,
                    negotiated_version,
                    incoming_decrypted: Vec::new(),
                    incoming_encrypted: remaining,
                });
            }

            if status == SEC_I_CONTINUE_NEEDED {
                if extra_bytes > 0 {
                    let start = in_buffer.len() - extra_bytes;
                    in_buffer = in_buffer[start..].to_vec();
                } else {
                    in_buffer.clear();
                }
                continue;
            }

            unsafe {
                (secur.p_delete_ctx)(&mut ctx_handle);
            }
            return Err(format_sspi_error(status, accept_untrusted_certs));
        }
    }

    /// The Schannel credential this stream was created with (shared with the control channel for
    /// data connections).
    pub fn credential(&self) -> &SharedTlsCredential {
        &self.credential
    }

    /// TLS version Schannel reported after the handshake (0 = unknown).
    pub fn negotiated_version(&self) -> TlsVersionNumber {
        self.negotiated_version
    }

    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.stream.local_addr()
    }

    /// Sends a TLS `close_notify` alert (`SCHANNEL_SHUTDOWN`), shuts down the write half,
    /// and drains any pending peer TLS records (such as TLS 1.3 `NewSessionTicket` or `close_notify`)
    /// so Winsock does not emit `TCP RST` on socket close.
    pub fn shutdown_tls(&mut self) -> std::io::Result<()> {
        let mut shutdown_type = SCHANNEL_SHUTDOWN;
        let mut in_buf = SecBuffer {
            cbBuffer: std::mem::size_of::<u32>() as u32,
            BufferType: SECBUFFER_TOKEN,
            pvBuffer: &mut shutdown_type as *mut u32 as *mut core::ffi::c_void,
        };
        let in_desc = SecBufferDesc {
            ulVersion: SECBUFFER_VERSION,
            cBuffers: 1,
            pBuffers: &mut in_buf,
        };
        let apply_status = unsafe { (self.secur.p_apply_control_token)(&self.ctx_handle, &in_desc) };
        if apply_status < 0 {
            crate::platform::console::log_event(
                "FTP-ERROR",
                &format!("TLS ApplyControlToken(SCHANNEL_SHUTDOWN) 失敗: 0x{:08X}", apply_status as u32),
            );
        } else {
            let mut out_buf = SecBuffer {
                cbBuffer: 0,
                BufferType: SECBUFFER_TOKEN,
                pvBuffer: std::ptr::null_mut(),
            };
            let mut out_desc = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 1,
                pBuffers: &mut out_buf,
            };
            let mut out_flags = 0u32;
            let flags = ISC_REQ_SEQUENCE_DETECT
                | ISC_REQ_REPLAY_DETECT
                | ISC_REQ_CONFIDENTIALITY
                | ISC_REQ_ALLOCATE_MEMORY
                | ISC_REQ_STREAM;
            let init_status = unsafe {
                (self.secur.p_init_ctx)(
                    &self.credential.0.handle,
                    &self.ctx_handle,
                    std::ptr::null(),
                    flags,
                    0,
                    0x10, // SECURITY_NATIVE_DREP
                    std::ptr::null(),
                    0,
                    &mut self.ctx_handle,
                    &mut out_desc,
                    &mut out_flags,
                    std::ptr::null_mut(),
                )
            };
            if init_status < 0 {
                crate::platform::console::log_event(
                    "FTP-ERROR",
                    &format!("TLS 關閉 InitializeSecurityContextW 失敗: 0x{:08X}", init_status as u32),
                );
            }
            if !out_buf.pvBuffer.is_null() && out_buf.cbBuffer > 0 {
                let slice = unsafe {
                    std::slice::from_raw_parts(
                        out_buf.pvBuffer as *const u8,
                        out_buf.cbBuffer as usize,
                    )
                };
                if let Err(e) = self.stream.write_all(slice) {
                    crate::platform::console::log_event(
                        "FTP-ERROR",
                        &format!("傳送 TLS close_notify 失敗: {}", e),
                    );
                }
                let _ = self.stream.flush();
                unsafe {
                    (self.secur.p_free_context_buffer)(out_buf.pvBuffer);
                }
            }
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Write);

        // Drain server-side TLS 1.3 post-handshake messages (e.g. NewSessionTicket) and peer
        // close_notify with a short timeout so closesocket() sends FIN instead of TCP RST.
        let prev_timeout = self.stream.read_timeout().ok().flatten();
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut drain_buf = [0u8; 4096];
        for _ in 0..64 {
            match self.read(&mut drain_buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        let _ = self.stream.set_read_timeout(prev_timeout);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        Ok(())
    }
}

/// Queries `SECPKG_ATTR_CONNECTION_INFO` for the protocol actually negotiated by `ctx`.
///
/// Returns `None` when the query fails or reports no protocol — the caller then fails closed if a
/// real minimum was configured (see [`enforce_tls_minimum`]).
fn query_connection_info(
    secur: &Secur32,
    ctx: &SecHandle,
) -> Option<SecPkgContext_ConnectionInfo> {
    let mut info = SecPkgContext_ConnectionInfo::default();
    let status = unsafe {
        (secur.p_query_attrs)(
            ctx,
            SECPKG_ATTR_CONNECTION_INFO,
            &mut info as *mut _ as *mut _,
        )
    };
    if status == SEC_E_OK && info.dwProtocol != 0 {
        Some(info)
    } else {
        None
    }
}
impl Write for SchannelStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let max_chunk = self.stream_sizes.cbMaximumMessage as usize;
        let chunk_len = buf.len().min(if max_chunk > 0 { max_chunk } else { 16384 });

        let header_len = self.stream_sizes.cbHeader as usize;
        let trailer_len = self.stream_sizes.cbTrailer as usize;
        let mut packet = vec![0u8; header_len + chunk_len + trailer_len];

        packet[header_len..header_len + chunk_len].copy_from_slice(&buf[..chunk_len]);

        let mut bufs = [
            SecBuffer {
                cbBuffer: header_len as u32,
                BufferType: SECBUFFER_STREAM_HEADER,
                pvBuffer: packet.as_mut_ptr() as *mut _,
            },
            SecBuffer {
                cbBuffer: chunk_len as u32,
                BufferType: SECBUFFER_DATA,
                pvBuffer: unsafe { packet.as_mut_ptr().add(header_len) as *mut _ },
            },
            SecBuffer {
                cbBuffer: trailer_len as u32,
                BufferType: SECBUFFER_STREAM_TRAILER,
                pvBuffer: unsafe { packet.as_mut_ptr().add(header_len + chunk_len) as *mut _ },
            },
            SecBuffer {
                cbBuffer: 0,
                BufferType: SECBUFFER_EMPTY,
                pvBuffer: std::ptr::null_mut(),
            },
        ];

        let mut desc = SecBufferDesc {
            ulVersion: SECBUFFER_VERSION,
            cBuffers: 4,
            pBuffers: bufs.as_mut_ptr(),
        };

        let status = unsafe { (self.secur.p_encrypt)(&self.ctx_handle, 0, &mut desc, 0) };
        if status != SEC_E_OK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("EncryptMessage failed: 0x{:08X}", status as u32),
            ));
        }

        let total_encrypted = bufs[0].cbBuffer + bufs[1].cbBuffer + bufs[2].cbBuffer;
        self.stream.write_all(&packet[..total_encrypted as usize])?;
        self.stream.flush()?;
        Ok(chunk_len)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

impl Read for SchannelStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if !self.incoming_decrypted.is_empty() {
                let to_copy = buf.len().min(self.incoming_decrypted.len());
                buf[..to_copy].copy_from_slice(&self.incoming_decrypted[..to_copy]);
                self.incoming_decrypted.drain(..to_copy);
                return Ok(to_copy);
            }

            if self.incoming_encrypted.is_empty() {
                let mut chunk = [0u8; 8192];
                let n = self.stream.read(&mut chunk)?;
                if n == 0 {
                    return Ok(0);
                }
                self.incoming_encrypted.extend_from_slice(&chunk[..n]);
            }

            let mut bufs = [
                SecBuffer {
                    cbBuffer: self.incoming_encrypted.len() as u32,
                    BufferType: SECBUFFER_DATA,
                    pvBuffer: self.incoming_encrypted.as_mut_ptr() as *mut _,
                },
                SecBuffer {
                    cbBuffer: 0,
                    BufferType: SECBUFFER_EMPTY,
                    pvBuffer: std::ptr::null_mut(),
                },
                SecBuffer {
                    cbBuffer: 0,
                    BufferType: SECBUFFER_EMPTY,
                    pvBuffer: std::ptr::null_mut(),
                },
                SecBuffer {
                    cbBuffer: 0,
                    BufferType: SECBUFFER_EMPTY,
                    pvBuffer: std::ptr::null_mut(),
                },
            ];

            let mut desc = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 4,
                pBuffers: bufs.as_mut_ptr(),
            };

            let status = unsafe {
                (self.secur.p_decrypt)(&self.ctx_handle, &mut desc, 0, std::ptr::null_mut())
            };

            if status == SEC_E_INCOMPLETE_MESSAGE {
                let mut chunk = [0u8; 8192];
                let n = self.stream.read(&mut chunk)?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Connection closed while waiting for full TLS record",
                    ));
                }
                self.incoming_encrypted.extend_from_slice(&chunk[..n]);
                continue;
            }

            let status_u32 = status as u32;

            if status_u32 == 0x00090321 {
                // In TLS 1.3, SEC_I_RENEGOTIATE means post-handshake message (NewSessionTicket / KeyUpdate).
                // Feed the extra buffer into InitializeSecurityContextW to update the TLS context!
                let extra_len = bufs
                    .iter()
                    .find(|b| (b.BufferType & 0xFF) == SECBUFFER_EXTRA)
                    .map(|b| b.cbBuffer as usize)
                    .unwrap_or(0);

                let extra_data = if extra_len > 0 {
                    let start = self.incoming_encrypted.len() - extra_len;
                    self.incoming_encrypted[start..].to_vec()
                } else {
                    Vec::new()
                };
                self.incoming_encrypted.clear();

                if !extra_data.is_empty() {
                    let mut in_sec_bufs = [
                        SecBuffer {
                            cbBuffer: extra_data.len() as u32,
                            BufferType: SECBUFFER_TOKEN,
                            pvBuffer: extra_data.as_ptr() as *mut _,
                        },
                        SecBuffer {
                            cbBuffer: 0,
                            BufferType: SECBUFFER_EMPTY,
                            pvBuffer: std::ptr::null_mut(),
                        },
                    ];
                    let in_desc = SecBufferDesc {
                        ulVersion: SECBUFFER_VERSION,
                        cBuffers: 2,
                        pBuffers: in_sec_bufs.as_mut_ptr(),
                    };

                    let mut out_token = vec![0u8; 16384];
                    let mut out_sec_buf = SecBuffer {
                        cbBuffer: out_token.len() as u32,
                        BufferType: SECBUFFER_TOKEN,
                        pvBuffer: out_token.as_mut_ptr() as *mut _,
                    };
                    let mut out_desc = SecBufferDesc {
                        ulVersion: SECBUFFER_VERSION,
                        cBuffers: 1,
                        pBuffers: &mut out_sec_buf,
                    };

                    let mut ctx_attrs = 0u32;
                    let _ = unsafe {
                        (self.secur.p_init_ctx)(
                            self.credential.handle(),
                            &self.ctx_handle,
                            std::ptr::null(),
                            ISC_REQ_SEQUENCE_DETECT
                                | ISC_REQ_REPLAY_DETECT
                                | ISC_REQ_CONFIDENTIALITY
                                | ISC_REQ_STREAM
                                | ISC_REQ_EXTENDED_ERROR
                                | ISC_REQ_USE_SUPPLIED_CREDS,
                            0,
                            0,
                            &in_desc,
                            0,
                            &mut self.ctx_handle,
                            &mut out_desc,
                            &mut ctx_attrs,
                            std::ptr::null_mut(),
                        )
                    };

                    if out_sec_buf.cbBuffer > 0 {
                        self.stream.write_all(&out_token[..out_sec_buf.cbBuffer as usize])?;
                        self.stream.flush()?;
                    }

                    let extra_after = in_sec_bufs
                        .iter()
                        .find(|b| (b.BufferType & 0xFF) == SECBUFFER_EXTRA)
                        .map(|b| b.cbBuffer as usize)
                        .unwrap_or(0);
                    if extra_after > 0 {
                        let start = extra_data.len() - extra_after;
                        self.incoming_encrypted = extra_data[start..].to_vec();
                    }
                }
                continue;
            }

            if status_u32 == 0x00090317 || status_u32 == 0x80090317 {
                self.incoming_encrypted.clear();
                return Ok(0);
            }

            if status != SEC_E_OK {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("DecryptMessage failed: 0x{:08X}", status as u32),
                ));
            }

            let mut data_buf: Option<(usize, usize)> = None;
            let mut extra_len = 0usize;

            for b in &bufs {
                if b.BufferType == SECBUFFER_DATA && b.cbBuffer > 0 {
                    let offset =
                        b.pvBuffer as usize - self.incoming_encrypted.as_ptr() as usize;
                    data_buf = Some((offset, b.cbBuffer as usize));
                } else if (b.BufferType & 0xFF) == SECBUFFER_EXTRA && b.cbBuffer > 0 {
                    extra_len = b.cbBuffer as usize;
                }
            }

            if let Some((offset, len)) = data_buf {
                self.incoming_decrypted
                    .extend_from_slice(&self.incoming_encrypted[offset..offset + len]);
            }

            if extra_len > 0 {
                let start = self.incoming_encrypted.len() - extra_len;
                self.incoming_encrypted = self.incoming_encrypted[start..].to_vec();
            } else {
                self.incoming_encrypted.clear();
            }
        }
    }
}

impl Drop for SchannelStream {
    fn drop(&mut self) {
        // Only the security context belongs to this stream. The credential is shared (control +
        // data channels) and is freed by `TlsCredentialInner::drop` when the last reference goes
        // away — freeing it here would break the other channels' session reuse.
        unsafe {
            (self.secur.p_delete_ctx)(&mut self.ctx_handle);
        }
    }
}

/// A remote file or folder entry returned from an FTP directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtpRemoteEntry {
    pub name: String,
    pub is_directory: bool,
    pub size: u64,
    pub write_time_low: u32,
    pub write_time_high: u32,
}

impl FtpRemoteEntry {
    /// Stores a Unix timestamp (seconds since 1970-01-01 UTC) in Windows `FILETIME` fields.
    pub fn set_unix_mtime(&mut self, unix_secs: i64) {
        if unix_secs <= 0 {
            self.write_time_low = 0;
            self.write_time_high = 0;
            return;
        }
        let ticks = (unix_secs as u64)
            .saturating_add(11_644_473_600)
            .saturating_mul(10_000_000);
        self.write_time_low = (ticks & 0xFFFF_FFFF) as u32;
        self.write_time_high = (ticks >> 32) as u32;
    }

    /// Extracts the Unix timestamp in seconds from `write_time_low` / `write_time_high`, if set.
    pub fn modified_unix_secs(&self) -> Option<i64> {
        let ticks = ((self.write_time_high as u64) << 32) | (self.write_time_low as u64);
        if ticks <= 116_444_736_000_000_000 {
            return None;
        }
        Some(((ticks - 116_444_736_000_000_000) / 10_000_000) as i64)
    }
}

/// Control stream: either plain TCP or TLS-encrypted TCP.
pub enum FtpControlStream {
    Plain(TcpStream),
    Tls(SchannelStream),
    None,
}

impl Read for FtpControlStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            FtpControlStream::Plain(s) => s.read(buf),
            FtpControlStream::Tls(s) => s.read(buf),
            FtpControlStream::None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Control stream closed",
            )),
        }
    }
}

impl Write for FtpControlStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            FtpControlStream::Plain(s) => s.write(buf),
            FtpControlStream::Tls(s) => s.write(buf),
            FtpControlStream::None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Control stream closed",
            )),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            FtpControlStream::Plain(s) => s.flush(),
            FtpControlStream::Tls(s) => s.flush(),
            FtpControlStream::None => Ok(()),
        }
    }
}

impl FtpControlStream {
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        match self {
            FtpControlStream::Plain(s) => s.local_addr(),
            FtpControlStream::Tls(s) => s.local_addr(),
            FtpControlStream::None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Control stream closed",
            )),
        }
    }
}

/// Data channel stream: either plain TCP or TLS-encrypted TCP.
pub enum FtpDataStream {
    Plain(TcpStream),
    Tls(SchannelStream),
}

impl FtpDataStream {
    /// Gracefully closes the upload data channel (sending TLS `close_notify` when encrypted)
    /// before reading the server's `226 Transfer complete` reply.
    pub fn finish_upload(mut self) -> std::io::Result<()> {
        match &mut self {
            FtpDataStream::Plain(s) => {
                s.flush()?;
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
            FtpDataStream::Tls(s) => {
                s.flush()?;
                let _ = s.shutdown_tls();
            }
        }
        Ok(())
    }
}

impl Read for FtpDataStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            FtpDataStream::Plain(s) => s.read(buf),
            FtpDataStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for FtpDataStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            FtpDataStream::Plain(s) => s.write(buf),
            FtpDataStream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            FtpDataStream::Plain(s) => s.flush(),
            FtpDataStream::Tls(s) => s.flush(),
        }
    }
}

/// Buffered control connection wrapper for sending commands and reading FTP responses.
pub struct FtpControl {
    pub stream: FtpControlStream,
    pub read_buf: Vec<u8>,
    /// Connect-time settings this connection honours (timeouts, keepalive, charset, …).
    options: crate::core::remote::FtpConnectOptions,
    /// When the last byte moved on the control connection (drives the NOOP keepalive).
    last_activity: std::time::Instant,
    /// Last directory we successfully `CWD`-ed into, so a repeat listing skips the round trip.
    current_dir: Option<String>,
}

impl FtpControl {
    fn new(
        stream: FtpControlStream,
        options: crate::core::remote::FtpConnectOptions,
    ) -> Self {
        Self {
            stream,
            read_buf: Vec::new(),
            options,
            last_activity: std::time::Instant::now(),
            current_dir: None,
        }
    }

    /// Sends `NOOP` when the control connection has been idle longer than the configured
    /// keepalive. Servers and NAT devices drop idle control channels, which used to surface as a
    /// mysterious failure part-way through a long transfer.
    fn keepalive_tick(&mut self) {
        if !self.options.keepalive_enabled {
            return;
        }
        let idle_limit = std::time::Duration::from_secs(self.options.keepalive_secs.max(5) as u64);
        if self.last_activity.elapsed() < idle_limit {
            return;
        }
        crate::platform::console::log_event("FTP", "傳送 NOOP 保持連線 (keepalive)。");
        let payload = b"NOOP\r\n";
        if self.stream.write_all(payload).is_ok() {
            let _ = self.stream.flush();
            self.last_activity = std::time::Instant::now();
            // Drain the 200 reply so the next real command does not read it as its own answer.
            let _ = self.read_response();
        }
    }

    pub fn read_line(&mut self) -> Result<String, String> {
        const MAX_FTP_LINE_BYTES: usize = 64 * 1024;
        let mut line_bytes = Vec::new();
        loop {
            if let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
                line_bytes.extend_from_slice(&self.read_buf[..=pos]);
                self.read_buf.drain(..=pos);
                let line_str = String::from_utf8_lossy(&line_bytes)
                    .trim_end_matches(|c| c == '\r' || c == '\n')
                    .to_string();
                return Ok(line_str);
            }
            if self.read_buf.len() >= MAX_FTP_LINE_BYTES {
                self.read_buf.clear();
                return Err("FTP control response line exceeded 64 KiB limit".to_string());
            }
            let mut chunk = [0u8; 2048];
            let n = self
                .stream
                .read(&mut chunk)
                .map_err(|e| format!("Socket read error: {}", e))?;
            if n == 0 {
                if !self.read_buf.is_empty() {
                    let s = String::from_utf8_lossy(&self.read_buf)
                        .trim_end_matches(|c| c == '\r' || c == '\n')
                        .to_string();
                    self.read_buf.clear();
                    return Ok(s);
                }
                return Err("Connection closed by remote host".to_string());
            }
            self.read_buf.extend_from_slice(&chunk[..n]);
        }
    }

    pub fn read_response(&mut self) -> Result<(u32, String), String> {
        const MAX_RESPONSE_LINES: usize = 4096;
        const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
        let mut full_text = String::new();
        let mut expected_code: Option<u32> = None;
        let mut is_multiline = false;
        let mut line_count = 0usize;

        loop {
            line_count += 1;
            if line_count > MAX_RESPONSE_LINES || full_text.len() > MAX_RESPONSE_BYTES {
                return Err("FTP server response exceeded safety limit".to_string());
            }
            let line = self.read_line()?;
            if !full_text.is_empty() {
                full_text.push('\n');
            }
            full_text.push_str(&line);

            if expected_code.is_none() {
                if line.len() >= 3 && line.is_char_boundary(3) {
                    if let Ok(code) = line[0..3].parse::<u32>() {
                        expected_code = Some(code);
                        if line.len() > 3 && line.as_bytes()[3] == b'-' {
                            is_multiline = true;
                        } else {
                            return Ok((code, full_text));
                        }
                    }
                }
            } else if is_multiline {
                if let Some(target_code) = expected_code {
                    let prefix = format!("{:03} ", target_code);
                    if line.starts_with(&prefix) || line == format!("{:03}", target_code) {
                        return Ok((target_code, full_text));
                    }
                }
            }
        }
    }

    pub fn send_command(&mut self, cmd: &str) -> Result<(), String> {
        // Keepalive first: an idle control channel may already be dead.
        if !cmd.eq_ignore_ascii_case("NOOP") {
            self.keepalive_tick();
        }
        let payload = format!("{}\r\n", cmd);
        self.stream
            .write_all(payload.as_bytes())
            .map_err(|e| format!("Failed to send FTP command: {}", e))?;
        self.stream
            .flush()
            .map_err(|e| format!("Failed to flush FTP command: {}", e))?;
        self.last_activity = std::time::Instant::now();
        Ok(())
    }

    pub fn execute(&mut self, cmd: &str) -> Result<(u32, String), String> {
        self.send_command(cmd)?;
        let response = self.read_response()?;
        self.last_activity = std::time::Instant::now();
        Ok(response)
    }

    /// Queries the server's current working directory via `PWD`.
    pub fn pwd(&mut self) -> Result<String, String> {
        let (code, msg) = self.execute("PWD")?;
        if !(200..300).contains(&code) {
            return Err(format!("FTP PWD failed ({} {})", code, msg.trim()));
        }
        if let Some(start) = msg.find('"') {
            if let Some(rest) = msg.get(start + 1..) {
                if let Some(end) = rest.find('"') {
                    let dir = rest[..end].replace("\"\"", "\"");
                    if !dir.is_empty() {
                        return Ok(dir);
                    }
                }
            }
        }
        Ok("/".to_string())
    }

    /// `CWD` into `dir`, skipping the round trip when we are already there (`cache_directory`).
    pub fn change_dir(&mut self, dir: &str) -> Result<(u32, String), String> {
        if self.options.cache_directory {
            if let Some(current) = &self.current_dir {
                if current == dir {
                    return Ok((250, format!("CWD cached: {dir}")));
                }
            }
        }
        let response = self.execute(&format!("CWD {}", dir))?;
        if (200..300).contains(&response.0) {
            self.current_dir = Some(dir.to_string());
        } else {
            self.current_dir = None;
        }
        Ok(response)
    }

    pub fn upgrade_to_tls(
        &mut self,
        host: &str,
        accept_untrusted_certs: bool,
    ) -> Result<(), String> {
        let range = TlsRange {
            min: self.options.min_tls_version,
            max_index: self.options.max_tls_version,
        };
        match std::mem::replace(&mut self.stream, FtpControlStream::None) {
            FtpControlStream::Plain(tcp) => {
                let tls = SchannelStream::connect(tcp, host, accept_untrusted_certs, range)?;
                self.stream = FtpControlStream::Tls(tls);
                Ok(())
            }
            FtpControlStream::Tls(tls) => {
                self.stream = FtpControlStream::Tls(tls);
                Ok(())
            }
            FtpControlStream::None => Err("No stream to upgrade to TLS".to_string()),
        }
    }

    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.stream.local_addr()
    }

    /// The control connection's Schannel credential, when the control channel is TLS.
    ///
    /// Handing this to [`SchannelStream::connect_with_credential`] is what lets a PROT P data
    /// channel resume the control channel's TLS session (FTPS session reuse).
    pub fn tls_credential(&self) -> Option<SharedTlsCredential> {
        match &self.stream {
            FtpControlStream::Tls(stream) => Some(stream.credential().clone()),
            _ => None,
        }
    }

    /// TLS version negotiated on the control channel (0 when the channel is plaintext).
    pub fn tls_version(&self) -> TlsVersionNumber {
        match &self.stream {
            FtpControlStream::Tls(stream) => stream.negotiated_version(),
            _ => 0,
        }
    }
}

/// Strips URL scheme, credentials, path and an embedded `:port` from a user-entered host.
/// An embedded numeric port overrides `port`. IPv6 literals in `[...]` are preserved.
pub fn sanitize_host(raw: &str, port: &mut u16) -> String {
    let mut s = raw.trim();
    if let Some(i) = s.find("://") {
        s = &s[i + 3..];
    }
    if let Some(i) = s.find('/') {
        s = &s[..i];
    }
    if let Some(i) = s.rfind('@') {
        s = &s[i + 1..];
    }
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            if let Some(p) = rest[end + 1..].strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) {
                *port = p;
            }
            return rest[..end].to_string();
        }
    }
    if s.matches(':').count() == 1 {
        if let Some((h, p)) = s.split_once(':') {
            if let Ok(p) = p.parse::<u16>() {
                *port = p;
            }
            return h.trim().to_string();
        }
    }
    s.to_string()
}

/// FTP file transfer client.
#[derive(Default)]
pub struct FtpClient;

impl FtpClient {
    /// Initializes the FTP subsystem.
    pub fn new() -> Result<Self, String> {
        Ok(Self)
    }

    /// Connects to an FTP / FTPS host with the default connect options.
    pub fn connect(
        &self,
        host: &str,
        port: u16,
        user: Option<&str>,
        pass: Option<&str>,
        passive: bool,
        use_ssl: bool,
        accept_untrusted_certs: bool,
    ) -> Result<FtpSession<'_>, String> {
        let options = crate::core::remote::FtpConnectOptions {
            passive,
            accept_untrusted_certs,
            ..Default::default()
        }
        .sanitized();
        self.connect_with_options(host, port, user, pass, use_ssl, options)
    }

    /// Connects honouring every setting from the site manager's Advanced dialog.
    pub fn connect_with_options(
        &self,
        host: &str,
        port: u16,
        user: Option<&str>,
        pass: Option<&str>,
        use_ssl: bool,
        options: crate::core::remote::FtpConnectOptions,
    ) -> Result<FtpSession<'_>, String> {
        let options = options.sanitized();
        let accept_untrusted_certs = options.accept_untrusted_certs;
        let tls_range = TlsRange {
            min: options.min_tls_version,
            max_index: options.max_tls_version,
        };
        // Be forgiving about pasted values such as "ftp://user@host:21/" or "@host".
        let mut port = port;
        let cleaned = sanitize_host(host, &mut port);
        let host = cleaned.as_str();
        if host.is_empty() {
            return Err("主機位址不可為空 (Host is empty)".to_string());
        }
        let is_implicit = use_ssl && port == 990;
        crate::platform::console::log_event(
            "FTP",
            &format!(
                "連線至伺服器 {}:{} (協定: {}, SSL: {}, 允許自簽/不受信任憑證: {}, 逾時: {}s, 保持連線: {}, 字集: {}, 緩衝: {}KB, TLS: {}.{}–{})",
                host,
                port,
                if is_implicit {
                    "FTPS Implicit"
                } else if use_ssl {
                    "FTPS Explicit"
                } else {
                    "FTP"
                },
                use_ssl,
                accept_untrusted_certs,
                options.timeout_secs,
                options.keepalive_enabled,
                options.charset_encoding,
                options.buffer_size_kb,
                tls_range.min_version() / 10,
                tls_range.min_version() % 10,
                tls_range.max_version()
            ),
        );

        let mut addrs: Vec<_> = format!("{}:{}", host, port)
            .to_socket_addrs()
            .map_err(|e| {
                let msg = format!("無法解析主機名稱 '{}:{}': {}", host, port, e);
                crate::platform::console::log_event("FTP-ERROR", &msg);
                msg
            })?
            .collect();

        // Honour the site's IP-version preference before connecting.
        if options.ip_version != 0 {
            let want_v4 = options.ip_version == 1;
            let filtered: Vec<_> = addrs
                .iter()
                .copied()
                .filter(|a| a.is_ipv4() == want_v4)
                .collect();
            if filtered.is_empty() {
                let msg = format!(
                    "主機 '{}' 沒有可用的 {} 位址 (site is set to {}-only)",
                    host,
                    if want_v4 { "IPv4" } else { "IPv6" },
                    if want_v4 { "IPv4" } else { "IPv6" }
                );
                crate::platform::console::log_event("FTP-ERROR", &msg);
                return Err(msg);
            }
            addrs = filtered;
        }

        if addrs.is_empty() {
            let msg = format!("無法解析主機位址 (DNS not found): '{}'", host);
            crate::platform::console::log_event("FTP-ERROR", &msg);
            return Err(msg);
        }

        let timeout = Duration::from_secs(options.timeout_secs.clamp(5, 120) as u64);
        let mut tcp = None;
        let mut last_err = None;

        for addr in addrs {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }

        let tcp = match tcp {
            Some(t) => t,
            None => {
                let err_str = last_err
                    .as_ref()
                    .map(format_network_error)
                    .unwrap_or_else(|| "連線逾時 (Connection timed out)".to_string());
                let msg = format!("無法連線至 FTP 主機 '{}:{}':\n{}", host, port, err_str);
                crate::platform::console::log_event("FTP-ERROR", &msg);
                return Err(msg);
            }
        };

        let io_timeout = Duration::from_secs(options.timeout_secs.max(5) as u64);
        tcp.set_read_timeout(Some(io_timeout)).ok();
        tcp.set_write_timeout(Some(io_timeout)).ok();
        tcp.set_nodelay(true).ok();

        let is_implicit = use_ssl && port == 990;
        let mut control = if is_implicit {
            crate::platform::console::log_event("FTP", "啟動 FTPS 隱式 TLS 握手 (Port 990)...");
            let tls_stream = SchannelStream::connect(tcp, host, accept_untrusted_certs, tls_range)?;
            crate::platform::console::log_event("FTP", "FTPS 隱式 TLS 握手完成。");
            FtpControl::new(FtpControlStream::Tls(tls_stream), options.clone())
        } else {
            FtpControl::new(FtpControlStream::Plain(tcp), options.clone())
        };

        // Read server greeting banner (220)
        let (greet_code, greet_msg) = control.read_response().map_err(|e| {
            let msg = format!("讀取伺服器問候橫幅失敗: {}", e);
            crate::platform::console::log_event("FTP-ERROR", &msg);
            msg
        })?;
        crate::platform::console::log_event(
            "FTP",
            &format!("伺服器問候回應: {} {}", greet_code, greet_msg.trim()),
        );
        if greet_code != 220 {
            let msg = format!("FTP 伺服器拒絕連線 (狀態碼: {}): {}", greet_code, greet_msg.trim());
            crate::platform::console::log_event("FTP-ERROR", &msg);
            return Err(msg);
        }

        // If Explicit FTPS (use_ssl and not port 990)
        let mut prot_p = false;
        if use_ssl && !is_implicit {
            crate::platform::console::log_event("FTP", "傳送 AUTH TLS 命令請求安全加密連線...");
            let (auth_code, auth_resp) = control.execute("AUTH TLS").map_err(|e| {
                let msg = format!("傳送 AUTH TLS 失敗: {}", e);
                crate::platform::console::log_event("FTP-ERROR", &msg);
                msg
            })?;
            crate::platform::console::log_event(
                "FTP",
                &format!("AUTH TLS 回應: {} {}", auth_code, auth_resp.trim()),
            );
            if auth_code == 234 {
                crate::platform::console::log_event(
                    "FTP",
                    "伺服器同意 TLS 加密 (234)。開始進行 Windows SSPI TLS 握手...",
                );
                control.upgrade_to_tls(host, accept_untrusted_certs)?;
                crate::platform::console::log_event(
                    "FTP",
                    "TLS 安全連線握手成功 (Schannel TLS 1.2/1.3)。",
                );
            } else {
                crate::platform::console::log_event("FTP", "AUTH TLS 未支援，嘗試 AUTH SSL...");
                let (ssl_code, ssl_resp) = control.execute("AUTH SSL")?;
                if ssl_code == 234 {
                    control.upgrade_to_tls(host, accept_untrusted_certs)?;
                    crate::platform::console::log_event("FTP", "TLS 安全連線握手成功 (AUTH SSL)。");
                } else {
                    let msg = format!(
                        "FTPS 錯誤：伺服器拒絕 AUTH TLS/SSL (代碼: {})\n伺服器回應: {}\n提示：伺服器可能未啟用 FTPS 或不允許顯式加密。",
                        ssl_code, ssl_resp.trim()
                    );
                    crate::platform::console::log_event("FTP-ERROR", &msg);
                    return Err(msg);
                }
            }
        }

        if use_ssl {
            let _ = control.execute("PBSZ 0");
            crate::platform::console::log_event("FTP", "設定 PBSZ 0 (保護緩衝區大小)");
            if let Ok((code, resp)) = control.execute("PROT P") {
                if code == 200 {
                    prot_p = true;
                    crate::platform::console::log_event("FTP", "設定 PROT P (資料傳輸通道加密)");
                } else {
                    crate::platform::console::log_event(
                        "FTP",
                        &format!("PROT P 回應 (代碼: {}): {}", code, resp.trim()),
                    );
                }
            }
        }

        // Authentication: USER and PASS
        let user_str = user.unwrap_or("anonymous");
        crate::platform::console::log_event("FTP", &format!("傳送帳號認證: USER {}...", user_str));
        let (user_code, user_resp) = control.execute(&format!("USER {}", user_str))?;
        crate::platform::console::log_event(
            "FTP",
            &format!("USER 回應: {} {}", user_code, user_resp.trim()),
        );
        if user_code == 331 {
            let pass_str = pass.unwrap_or("");
            crate::platform::console::log_event("FTP", "需要密碼 (331)，傳送 PASS ******...");
            let (pass_code, pass_resp) = control.execute(&format!("PASS {}", pass_str))?;
            crate::platform::console::log_event(
                "FTP",
                &format!("PASS 回應: {} {}", pass_code, pass_resp.trim()),
            );
            if pass_code != 230 {
                let msg = format_ftp_auth_error(pass_code, &pass_resp, user_str);
                crate::platform::console::log_event("FTP-ERROR", &msg);
                return Err(msg);
            }
        } else if user_code != 230 {
            let msg = format_ftp_auth_error(user_code, &user_resp, user_str);
            crate::platform::console::log_event("FTP-ERROR", &msg);
            return Err(msg);
        }
        crate::platform::console::log_event("FTP", "身分認證成功 (230 使用者已登入)。");

        let _ = control.execute("TYPE I");
        let _ = control.execute("OPTS UTF8 ON");

        Ok(FtpSession {
            client: self,
            control: Mutex::new(control),
            host: host.to_string(),
            port,
            passive: options.passive,
            use_ssl,
            prot_p,
            accept_untrusted_certs,
            options,
        })
    }
}

/// Active FTP connection session.
pub struct FtpSession<'a> {
    pub client: &'a FtpClient,
    control: Mutex<FtpControl>,
    pub host: String,
    pub port: u16,
    pub passive: bool,
    pub use_ssl: bool,
    pub prot_p: bool,
    pub accept_untrusted_certs: bool,
    /// Resolved site settings this session honours (charset, buffer, timeouts, …).
    pub options: crate::core::remote::FtpConnectOptions,
}

/// Decodes `MLSD` / `LIST` bytes using the configured charset.
///
/// The listing text carries the file names, so decoding with the wrong code page turns every
/// non-ASCII name into mojibake (`String::from_utf8_lossy` alone did that for GBK/Big5 servers).
pub fn decode_ftp_text(bytes: &[u8], charset: &str) -> String {
    fn codepage_for(charset: &str) -> u32 {
        match charset.trim().to_ascii_uppercase().as_str() {
            "ANSI" => 0, // CP_ACP
            "GBK" | "GB18030" | "CP936" => 936,
            "BIG5" | "CP950" => 950,
            "ISO-8859-1" | "LATIN1" => 28591,
            "SHIFT-JIS" | "SJIS" | "CP932" => 932,
            _ => 0,
        }
    }

    fn via_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        const FLAGS: windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS =
            windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        // SAFETY: `bytes` is a live slice; the length query passes no output buffer.
        let needed = unsafe {
            windows::Win32::Globalization::MultiByteToWideChar(code_page, FLAGS, bytes, None)
        };
        if needed <= 0 {
            return None;
        }
        let mut buffer = vec![0u16; needed as usize];
        // SAFETY: the out buffer is exactly `needed` UTF-16 units.
        let written = unsafe {
            windows::Win32::Globalization::MultiByteToWideChar(
                code_page,
                FLAGS,
                bytes,
                Some(&mut buffer),
            )
        };
        if written <= 0 {
            return None;
        }
        buffer.truncate(written as usize);
        Some(String::from_utf16_lossy(&buffer))
    }

    let normalized = charset.trim().to_ascii_uppercase();
    match normalized.as_str() {
        // "Auto": honour UTF-8 when the server actually sends valid UTF-8 (OPTS UTF8 ON), otherwise
        // fall back to the system ANSI code page, which is what older servers emit.
        "AUTO" | "" => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => via_code_page(bytes, 0)
                .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
        },
        "UTF-8" | "UTF8" => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => {
                crate::platform::console::log_event(
                    "FTP",
                    "伺服器宣稱 UTF-8 但 listing 含無效位元組，已改用 ANSI 解碼。",
                );
                via_code_page(bytes, 0)
                    .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
            }
        },
        _ => via_code_page(bytes, codepage_for(&normalized))
            .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// TLS protocol range requested by the site settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsRange {
    /// 0 = TLS 1.0 … 3 = TLS 1.3.
    pub min: u8,
    /// 0 = TLS 1.2, 1 = TLS 1.3.
    pub max_index: u8,
}

impl Default for TlsRange {
    fn default() -> Self {
        // Matches the FtpSite defaults: TLS 1.2 minimum, TLS 1.3 maximum.
        Self {
            min: 2,
            max_index: 1,
        }
    }
}

impl TlsRange {
    /// Highest TLS version number (1.0 → 10, 1.1 → 11, 1.2 → 12, 1.3 → 13).
    pub fn max_version(&self) -> u8 {
        match self.max_index {
            1 => 13,
            _ => 12,
        }
    }

    /// Lowest TLS version number.
    pub fn min_version(&self) -> u8 {
        10u8.saturating_add(self.min.min(3))
    }

    /// `grbitProtocol` mask for the legacy `SCHANNEL_CRED` path.
    pub fn allowed_mask(&self) -> u32 {
        let mut mask = 0u32;
        if self.min_version() <= 10 && self.max_version() >= 10 {
            mask |= SP_PROT_TLS1_0_CLIENT;
        }
        if self.min_version() <= 11 && self.max_version() >= 11 {
            mask |= SP_PROT_TLS1_1_CLIENT;
        }
        if self.min_version() <= 12 && self.max_version() >= 12 {
            mask |= SP_PROT_TLS1_2_CLIENT;
        }
        if self.max_version() >= 13 {
            mask |= SP_PROT_TLS1_3_CLIENT;
        }
        if mask == 0 {
            // An impossible range (min 1.3 with max 1.2) must not disable TLS entirely.
            SP_PROT_TLS1_2_CLIENT | SP_PROT_TLS1_3_CLIENT
        } else {
            mask
        }
    }

    /// `grbitDisabledProtocols` mask for the `SCH_CREDENTIALS` v5 path (TLS 1.3 capable).
    pub fn disabled_mask(&self) -> u32 {
        let mut disabled = SP_PROT_SSL3_CLIENT;
        if self.min_version() > 10 {
            disabled |= SP_PROT_TLS1_0_CLIENT;
        }
        if self.min_version() > 11 {
            disabled |= SP_PROT_TLS1_1_CLIENT;
        }
        if self.min_version() > 12 {
            disabled |= SP_PROT_TLS1_2_CLIENT;
        }
        if self.max_version() < 13 {
            disabled |= SP_PROT_TLS1_3_CLIENT;
        }
        disabled
    }

    /// True when the caller narrowed the range away from "everything Windows supports".
    pub fn is_narrowed(&self) -> bool {
        self.min_version() > 10 || self.max_version() < 13
    }
}

/// Decodes `MLSD` / `LIST` text for a session (thin wrapper used by the listing code).
fn decode_listing(bytes: &[u8], options: &crate::core::remote::FtpConnectOptions) -> String {
    decode_ftp_text(bytes, &options.charset_encoding)
}

/// Parses the payload of a `SIZE` reply (`"213 12345"` or `"12345"`) into a byte count.
pub fn parse_ftp_size_response(resp: &str) -> Option<u64> {
    resp.split_whitespace().last()?.trim().parse::<u64>().ok()
}

/// Returns the remote sidecar marker path used to verify interrupted SuperCopy uploads.
pub fn scpart_marker_path(remote_path: &str) -> String {
    format!("{}.scpart", remote_path)
}

/// Formats the `.scpart` sidecar metadata matching a local source file's size and mtime.
pub fn format_scpart_marker(size: u64, mtime_secs: u64) -> String {
    format!("supercopy-resume-v1\nsize={}\nmtime={}\n", size, mtime_secs)
}

/// Parses a `.scpart` sidecar payload back into `(size, mtime_secs)`.
pub fn parse_scpart_marker(text: &str) -> Option<(u64, u64)> {
    let mut header_ok = false;
    let mut size: Option<u64> = None;
    let mut mtime: Option<u64> = None;
    for line in text.lines().map(str::trim) {
        if line == "supercopy-resume-v1" {
            header_ok = true;
        } else if let Some(val) = line.strip_prefix("size=") {
            size = val.trim().parse::<u64>().ok();
        } else if let Some(val) = line.strip_prefix("mtime=") {
            mtime = val.trim().parse::<u64>().ok();
        }
    }
    if header_ok {
        Some((size?, mtime?))
    } else {
        None
    }
}

pub fn parse_pasv_response(resp: &str) -> Option<(String, u16)> {
    if let Some(open) = resp.find('(') {
        if let Some(close) = resp[open..].find(')') {
            let inner = &resp[open + 1..open + close];
            let parts: Vec<&str> = inner.split(',').map(|s| s.trim()).collect();
            if parts.len() >= 6 {
                if let (Ok(h1), Ok(h2), Ok(h3), Ok(h4), Ok(p1), Ok(p2)) = (
                    parts[0].parse::<u8>(),
                    parts[1].parse::<u8>(),
                    parts[2].parse::<u8>(),
                    parts[3].parse::<u8>(),
                    parts[4].parse::<u16>(),
                    parts[5].parse::<u16>(),
                ) {
                    let ip = format!("{}.{}.{}.{}", h1, h2, h3, h4);
                    let port = p1 * 256 + p2;
                    return Some((ip, port));
                }
            }
        }
    }

    let chars: Vec<char> = resp.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == ',') {
                i += 1;
            }
            let sub: String = chars[start..i].iter().collect();
            let parts: Vec<&str> = sub.split(',').collect();
            if parts.len() == 6 {
                if let (Ok(h1), Ok(h2), Ok(h3), Ok(h4), Ok(p1), Ok(p2)) = (
                    parts[0].parse::<u8>(),
                    parts[1].parse::<u8>(),
                    parts[2].parse::<u8>(),
                    parts[3].parse::<u8>(),
                    parts[4].parse::<u16>(),
                    parts[5].parse::<u16>(),
                ) {
                    let ip = format!("{}.{}.{}.{}", h1, h2, h3, h4);
                    let port = p1 * 256 + p2;
                    return Some((ip, port));
                }
            }
        } else {
            i += 1;
        }
    }

    None
}

/// Parses an RFC 2428 EPSV response (e.g. `229 Entering Extended Passive Mode (|||55714|)`).
pub fn parse_epsv_response(resp: &str) -> Option<u16> {
    if let Some(open) = resp.find('(') {
        if let Some(close) = resp[open..].find(')') {
            let inner = &resp[open + 1..open + close];
            if let Some(delim) = inner.chars().next() {
                let parts: Vec<&str> = inner.split(delim).collect();
                for part in parts.iter().rev() {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        if let Ok(port) = trimmed.parse::<u16>() {
                            return Some(port);
                        }
                    }
                }
            }
        }
    }
    None
}

fn make_ftp_entry(
    name: String,
    is_directory: bool,
    size: u64,
    mtime_unix: Option<i64>,
) -> FtpRemoteEntry {
    let mut entry = FtpRemoteEntry {
        name,
        is_directory,
        size,
        write_time_low: 0,
        write_time_high: 0,
    };
    if let Some(ts) = mtime_unix {
        entry.set_unix_mtime(ts);
    }
    entry
}

fn parse_mlsd_modify(val: &str) -> Option<i64> {
    let digits = val.split('.').next().unwrap_or("").trim();
    if digits.len() < 14 || !digits.as_bytes()[..14].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = digits[0..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..8].parse().ok()?;
    let hour: u32 = digits[8..10].parse().ok()?;
    let minute: u32 = digits[10..12].parse().ok()?;
    let second: u32 = digits[12..14].parse().ok()?;
    crate::core::browser::unix_secs_from_ymd_hms(year, month, day, hour, minute, second)
}

fn parse_month_abbrev(s: &str) -> Option<u32> {
    match s.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_dos_datetime(date_str: &str, time_str: &str) -> Option<i64> {
    let date_parts: Vec<&str> = date_str.split(['-', '/']).collect();
    if date_parts.len() != 3 {
        return None;
    }
    let (year, month, day) = if date_parts[0].len() == 4 {
        (
            date_parts[0].parse::<i32>().ok()?,
            date_parts[1].parse::<u32>().ok()?,
            date_parts[2].parse::<u32>().ok()?,
        )
    } else {
        let m = date_parts[0].parse::<u32>().ok()?;
        let d = date_parts[1].parse::<u32>().ok()?;
        let raw_y = date_parts[2].parse::<i32>().ok()?;
        let y = if raw_y < 100 {
            if raw_y >= 70 { 1900 + raw_y } else { 2000 + raw_y }
        } else {
            raw_y
        };
        (y, m, d)
    };

    let upper = time_str.trim().to_ascii_uppercase();
    let (core, is_pm, has_meridiem) = if let Some(s) = upper.strip_suffix("PM") {
        (s.trim(), true, true)
    } else if let Some(s) = upper.strip_suffix("AM") {
        (s.trim(), false, true)
    } else {
        (upper.as_str(), false, false)
    };
    let mut tparts = core.split(':');
    let mut hour: u32 = tparts.next()?.parse().ok()?;
    let minute: u32 = tparts.next()?.parse().ok()?;
    let second: u32 = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    if has_meridiem {
        if !(1..=12).contains(&hour) {
            return None;
        }
        if is_pm && hour < 12 {
            hour += 12;
        } else if !is_pm && hour == 12 {
            hour = 0;
        }
    }
    crate::core::browser::unix_secs_from_ymd_hms(year, month, day, hour, minute, second)
}

fn parse_unix_datetime(mon_str: &str, day_str: &str, time_or_year: &str) -> Option<i64> {
    let month = parse_month_abbrev(mon_str)?;
    let day: u32 = day_str.parse().ok()?;
    if let Some((hh, mm)) = time_or_year.split_once(':') {
        let hour: u32 = hh.parse().ok()?;
        let (minute_part, sec_part) = mm.split_once(':').unwrap_or((mm, "0"));
        let minute: u32 = minute_part.parse().ok()?;
        let second: u32 = sec_part.parse().unwrap_or(0);
        // SAFETY: `GetSystemTime` writes into a stack `SYSTEMTIME`.
        let st = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
        let cur_year = i32::from(st.wYear);
        let now_unix = crate::core::browser::unix_secs_from_ymd_hms(
            cur_year,
            u32::from(st.wMonth),
            u32::from(st.wDay),
            u32::from(st.wHour),
            u32::from(st.wMinute),
            u32::from(st.wSecond),
        )
        .unwrap_or(i64::MAX);
        if let Some(ts) =
            crate::core::browser::unix_secs_from_ymd_hms(cur_year, month, day, hour, minute, second)
        {
            if ts > now_unix.saturating_add(86_400) {
                if let Some(prev) = crate::core::browser::unix_secs_from_ymd_hms(
                    cur_year - 1,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                ) {
                    return Some(prev);
                }
            }
            return Some(ts);
        }
        return crate::core::browser::unix_secs_from_ymd_hms(
            cur_year - 1,
            month,
            day,
            hour,
            minute,
            second,
        );
    }
    let year: i32 = time_or_year.parse().ok()?;
    crate::core::browser::unix_secs_from_ymd_hms(year, month, day, 0, 0, 0)
}

fn split_mlsd_facts_and_name(line: &str) -> Option<(&str, &str)> {
    let (facts, rest) = line.split_once(' ')?;
    if facts.is_empty() {
        return None;
    }
    let mut saw_fact = false;
    for token in facts.split(';') {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        if !t.contains('=') {
            return None;
        }
        saw_fact = true;
    }
    if saw_fact {
        Some((facts, rest.trim()))
    } else {
        None
    }
}

pub fn parse_listing_line(line: &str) -> Option<FtpRemoteEntry> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    if let Some((facts, name)) = split_mlsd_facts_and_name(line) {
        if name == "." || name == ".." || name.is_empty() {
            return None;
        }

        let mut is_directory = false;
        let mut size = 0u64;
        let mut mtime_unix: Option<i64> = None;

        for fact in facts.split(';') {
            let f = fact.trim();
            if f.is_empty() {
                continue;
            }
            let mut parts = f.splitn(2, '=');
            let key = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            let val = parts.next().unwrap_or("").trim();
            match key.as_str() {
                "type" => {
                    let lower = val.to_ascii_lowercase();
                    if lower == "dir" || lower == "cdir" || lower == "pdir" {
                        is_directory = true;
                    }
                }
                "size" => {
                    size = val.parse().unwrap_or(0);
                }
                "modify" => {
                    mtime_unix = parse_mlsd_modify(val);
                }
                _ => {}
            }
        }

        return Some(make_ftp_entry(name.to_string(), is_directory, size, mtime_unix));
    }

    let ws_parts: Vec<&str> = line.split_whitespace().collect();

    if let Some(idx) = line.find("<DIR>") {
        let name = line[idx + 5..].trim();
        if name != "." && name != ".." && !name.is_empty() {
            let mtime_unix = if ws_parts.len() >= 2 {
                parse_dos_datetime(ws_parts[0], ws_parts[1])
            } else {
                None
            };
            return Some(make_ftp_entry(name.to_string(), true, 0, mtime_unix));
        }
    }

    if ws_parts.len() >= 4 {
        let upper_time = ws_parts[1].to_ascii_uppercase();
        if upper_time.ends_with("AM") || upper_time.ends_with("PM") {
            if let Ok(size) = ws_parts[2].parse::<u64>() {
                let name = ws_parts[3..].join(" ");
                if name != "." && name != ".." && !name.is_empty() {
                    let mtime_unix = parse_dos_datetime(ws_parts[0], ws_parts[1]);
                    return Some(make_ftp_entry(name, false, size, mtime_unix));
                }
            }
        }
    }

    if ws_parts.len() >= 9 {
        let perm = ws_parts[0];
        let is_directory = perm.starts_with('d');
        let size = ws_parts[4].parse::<u64>().unwrap_or(0);
        let mtime_unix = parse_unix_datetime(ws_parts[5], ws_parts[6], ws_parts[7]);
        let raw_name = ws_parts[8..].join(" ");
        let name = if perm.starts_with('l') && raw_name.contains(" -> ") {
            raw_name
                .split(" -> ")
                .next()
                .unwrap_or(&raw_name)
                .trim()
                .to_string()
        } else {
            raw_name
        };

        if name != "." && name != ".." && !name.is_empty() {
            return Some(make_ftp_entry(name, is_directory, size, mtime_unix));
        }
    }

    if ws_parts.len() >= 8 && parse_month_abbrev(ws_parts[4]).is_some() {
        let perm = ws_parts[0];
        let is_directory = perm.starts_with('d');
        let size = ws_parts[3].parse::<u64>().unwrap_or(0);
        let mtime_unix = parse_unix_datetime(ws_parts[4], ws_parts[5], ws_parts[6]);
        let raw_name = ws_parts[7..].join(" ");
        let name = if perm.starts_with('l') && raw_name.contains(" -> ") {
            raw_name
                .split(" -> ")
                .next()
                .unwrap_or(&raw_name)
                .trim()
                .to_string()
        } else {
            raw_name
        };
        if name != "." && name != ".." && !name.is_empty() {
            return Some(make_ftp_entry(name, is_directory, size, mtime_unix));
        }
    }

    None
}

enum FtpPreparedTransport {
    Passive(TcpStream),
    Active(TcpListener),
}

impl<'a> FtpSession<'a> {
    /// TLS version negotiated on the control channel (0 for plain FTP or when unknown).
    ///
    /// This is the observed version that [`enforce_tls_minimum`] checks, exposed so callers and
    /// tests can report it honestly instead of assuming the configured range was honoured.
    pub fn control_tls_version(&self) -> TlsVersionNumber {
        match self.control.lock() {
            Ok(control) => control.tls_version(),
            Err(_) => 0,
        }
    }

    /// The control channel's shared Schannel credential (`None` for plain FTP).
    ///
    /// Its [`SharedTlsCredential::handshake_count`] increases when a data channel reuses it, which
    /// is how session reuse is observed from the outside (Schannel exposes no "did this handshake
    /// resume?" flag).
    pub fn control_tls_credential(&self) -> Option<SharedTlsCredential> {
        match self.control.lock() {
            Ok(control) => control.tls_credential(),
            Err(_) => None,
        }
    }

    fn prepare_data_transport(
        &self,
        control: &mut FtpControl,
    ) -> Result<FtpPreparedTransport, String> {
        if self.passive {
            let mut port_opt: Option<u16> = None;

            // 1. Try EPSV first (RFC 2428 Extended Passive Mode)
            let (epsv_code, epsv_resp) = control.execute("EPSV").unwrap_or((0, String::new()));
            if epsv_code == 229 {
                if let Some(port) = parse_epsv_response(&epsv_resp) {
                    crate::platform::console::log_event(
                        "FTP",
                        &format!("伺服器同意延伸被動模式 (EPSV 229)，資料通訊埠: {}...", port),
                    );
                    port_opt = Some(port);
                }
            }

            // 2. Fall back to PASV (RFC 959) if EPSV not available
            let (target_host, data_port) = if let Some(port) = port_opt {
                (self.host.clone(), port)
            } else {
                let (pasv_code, pasv_resp) = control.execute("PASV")?;
                if pasv_code != 227 {
                    let msg = format!("FTP PASV 失敗 (代碼 {}): {}", pasv_code, pasv_resp.trim());
                    crate::platform::console::log_event("FTP-ERROR", &msg);
                    return Err(msg);
                }

                let (pasv_ip, pasv_p) = parse_pasv_response(&pasv_resp)
                    .ok_or_else(|| format!("無法解析 PASV 回應: {}", pasv_resp.trim()))?;

                if pasv_ip != self.host {
                    crate::platform::console::log_event(
                        "FTP",
                        &format!(
                            "伺服器回傳 PASV 位址 ({}:{}) 與連線主機 ({}) 不同。依據 RFC 2577 規範，優先使用連線主機位址 {}:{} 開啟資料通道...",
                            pasv_ip, pasv_p, self.host, self.host, pasv_p
                        ),
                    );
                } else {
                    crate::platform::console::log_event(
                        "FTP",
                        &format!("開啟 PASV 資料通道: {}:{}...", pasv_ip, pasv_p),
                    );
                }

                (self.host.clone(), pasv_p)
            };

            // Connect TCP socket to target_host:data_port
            let mut data_tcp = None;
            let mut last_err = None;

            if let Ok(addrs) = format!("{}:{}", target_host, data_port).to_socket_addrs() {
                for addr in addrs {
                    match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                        Ok(s) => {
                            data_tcp = Some(s);
                            break;
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
            }

            let data_tcp = data_tcp.ok_or_else(|| {
                let err_str = last_err
                    .as_ref()
                    .map(format_network_error)
                    .unwrap_or_else(|| "連線失敗".to_string());
                let msg = format!("無法連接至資料通道埠 {}: {}", data_port, err_str);
                crate::platform::console::log_event("FTP-ERROR", &msg);
                msg
            })?;

            data_tcp.set_read_timeout(Some(Duration::from_secs(30))).ok();
            data_tcp.set_write_timeout(Some(Duration::from_secs(30))).ok();
            data_tcp.set_nodelay(true).ok();

            Ok(FtpPreparedTransport::Passive(data_tcp))
        } else {
            // Active mode: bind local TcpListener and issue EPRT or PORT
            let listener = TcpListener::bind("0.0.0.0:0")
                .map_err(|e| format!("無法建立主動模式接聽通訊埠 (TcpListener bind failed): {}", e))?;
            let listen_port = listener
                .local_addr()
                .map_err(|e| format!("無法取得接聽通訊埠: {}", e))?
                .port();

            let local_ip = control
                .local_addr()
                .map_err(|e| format!("無法取得控制通道本端 IP: {}", e))?
                .ip();

            // Try EPRT first (RFC 2428)
            let eprt_cmd = format!("EPRT |1|{}|{}|", local_ip, listen_port);
            crate::platform::console::log_event("FTP", &format!("主動模式傳送命令: {}...", eprt_cmd));
            let (code, _resp) = control.execute(&eprt_cmd).unwrap_or((0, String::new()));

            if code != 200 {
                // Fall back to PORT (RFC 959)
                let ip_str = local_ip.to_string();
                let ip_parts: Vec<&str> = ip_str.split('.').collect();
                if ip_parts.len() == 4 {
                    let port_h = listen_port / 256;
                    let port_l = listen_port % 256;
                    let port_cmd = format!(
                        "PORT {},{},{},{},{},{}",
                        ip_parts[0], ip_parts[1], ip_parts[2], ip_parts[3], port_h, port_l
                    );
                    crate::platform::console::log_event(
                        "FTP",
                        &format!("EPRT 不支援，改用 PORT: {}...", port_cmd),
                    );
                    let (p_code, p_resp) = control.execute(&port_cmd)?;
                    if p_code != 200 {
                        let msg = format!(
                            "FTP 主動模式 PORT/EPRT 命令均被伺服器拒絕 (代碼 {}): {}",
                            p_code,
                            p_resp.trim()
                        );
                        crate::platform::console::log_event("FTP-ERROR", &msg);
                        return Err(msg);
                    }
                } else {
                    return Err(format!("主動模式 EPRT 失敗且非 IPv4 位址: {}", eprt_cmd));
                }
            }

            Ok(FtpPreparedTransport::Active(listener))
        }
    }

    fn execute_data_command(
        &self,
        control: &mut FtpControl,
        cmd: &str,
    ) -> Result<FtpDataStream, String> {
        let transport = self.prepare_data_transport(control)?;

        let (cmd_code, cmd_resp) = control.execute(cmd)?;
        if cmd_code != 150 && cmd_code != 125 {
            return Err(format!(
                "FTP 命令 '{}' 失敗 (代碼 {}): {}",
                cmd,
                cmd_code,
                cmd_resp.trim()
            ));
        }

        let tcp_socket = match transport {
            FtpPreparedTransport::Passive(s) => s,
            FtpPreparedTransport::Active(listener) => {
                crate::platform::console::log_event("FTP", "主動模式等待伺服器連入資料通道...");
                let _ = listener.set_nonblocking(true);
                let deadline = std::time::Instant::now()
                    + Duration::from_secs(self.options.timeout_secs.max(5) as u64);
                let (s, peer_addr) = loop {
                    match listener.accept() {
                        Ok(pair) => break pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if std::time::Instant::now() >= deadline {
                                return Err("主動模式伺服器連入超時 (Active FTP accept timeout)".to_string());
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(e) => {
                            return Err(format!("主動模式伺服器連入超時或失敗: {}", e));
                        }
                    }
                };
                let _ = s.set_nonblocking(false);
                crate::platform::console::log_event(
                    "FTP",
                    &format!("主動模式伺服器已連入: {}", peer_addr),
                );
                let data_timeout = Duration::from_secs(self.options.timeout_secs.max(5) as u64);
                s.set_read_timeout(Some(data_timeout)).ok();
                s.set_write_timeout(Some(data_timeout)).ok();
                s.set_nodelay(true).ok();
                s
            }
        };

        if self.prot_p {
            let range = TlsRange {
                min: self.options.min_tls_version,
                max_index: self.options.max_tls_version,
            };

            // FTPS session reuse: a server may require the data connection's TLS session to match
            // the control connection's. Schannel keeps that session state per credential handle,
            // so reusing the control channel's credential is what makes it resumable; acquiring a
            // fresh credential guarantees a full, independent handshake that those servers reject.
            let control_credential = control.tls_credential();
            let plan = plan_data_tls(control_credential.as_ref(), self.options.reuse_tls_session);
            if plan == DataTlsPlan::ReuseControlCredential {
                crate::platform::console::log_event(
                    "FTP",
                    "為資料傳輸通道執行 TLS 握手 (PROT P，重用控制連線的 Schannel 認證以恢復工作階段)...",
                );
            } else {
                crate::platform::console::log_event(
                    "FTP",
                    "為資料傳輸通道執行 TLS 握手 (PROT P，使用獨立認證；未啟用工作階段重用)...",
                );
            }

            let tls_stream = match plan {
                DataTlsPlan::ReuseControlCredential => match control_credential {
                    Some(credential) => SchannelStream::connect_with_credential(
                        tcp_socket,
                        &self.host,
                        credential,
                        range,
                    ),
                    None => SchannelStream::connect(
                        tcp_socket,
                        &self.host,
                        self.accept_untrusted_certs,
                        range,
                    ),
                },
                DataTlsPlan::FreshCredential => SchannelStream::connect(
                    tcp_socket,
                    &self.host,
                    self.accept_untrusted_certs,
                    range,
                ),
            }
            .map_err(|e| data_channel_tls_error(&e, self.options.reuse_tls_session))?;

            crate::platform::console::log_event(
                "FTP",
                &format!(
                    "資料傳輸通道 TLS 握手完成 (協商版本 {})。",
                    format_tls_version(tls_stream.negotiated_version())
                ),
            );
            Ok(FtpDataStream::Tls(tls_stream))
        } else {
            Ok(FtpDataStream::Plain(tcp_socket))
        }
    }

    /// Lists remote entries matching a search path/mask (e.g. `/path/*` or `/path/` or `/`).
    /// Returns an error if `CWD` is rejected by the server (e.g. `550 No such file or directory`).
    pub fn list_directory(&self, path_or_pattern: &str) -> Result<Vec<FtpRemoteEntry>, String> {
        let (_, entries) = self.list_directory_internal(path_or_pattern, false)?;
        Ok(entries)
    }

    /// Lists remote entries for interactive File Explorer browsing.
    /// If `CWD` returns a non-2xx error (e.g. `550` on a chrooted server where `/home` does not exist),
    /// falls back to `PWD` (or `/`) and returns `(resolved_dir, entries)` so the UI path stays synced.
    pub fn list_directory_for_browser(
        &self,
        path_or_pattern: &str,
    ) -> Result<(String, Vec<FtpRemoteEntry>), String> {
        self.list_directory_internal(path_or_pattern, true)
    }

    fn list_directory_internal(
        &self,
        path_or_pattern: &str,
        fallback_to_pwd_on_cwd_error: bool,
    ) -> Result<(String, Vec<FtpRemoteEntry>), String> {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;

        let clean = path_or_pattern.trim();
        let target_dir = if clean.is_empty() || clean == "/" || clean == "." {
            "/"
        } else {
            clean.trim_end_matches(['/', '\\'])
        };

        crate::platform::console::log_event(
            "FTP",
            &format!("列出目錄內容 (CWD '{}')...", target_dir),
        );
        let (cwd_code, cwd_msg) = control
            .change_dir(target_dir)
            .map_err(|e| format!("無法切換至目錄 '{}': {}", target_dir, e))?;

        let resolved_dir = if (200..300).contains(&cwd_code) {
            target_dir.to_string()
        } else if fallback_to_pwd_on_cwd_error {
            let actual_pwd = control.pwd().unwrap_or_else(|_| "/".to_string());
            let normalized_pwd = if actual_pwd.trim().is_empty() {
                "/".to_string()
            } else {
                actual_pwd
            };
            crate::platform::console::log_event(
                "FTP",
                &format!(
                    "CWD '{}' 回應 {} {}，自動同步至伺服器目錄 '{}'",
                    target_dir,
                    cwd_code,
                    cwd_msg.trim(),
                    normalized_pwd
                ),
            );
            normalized_pwd
        } else {
            return Err(format!(
                "FTP CWD '{}' failed ({} {})",
                target_dir,
                cwd_code,
                cwd_msg.trim()
            ));
        };

        let mut data_stream = match self.execute_data_command(&mut control, "MLSD") {
            Ok(s) => s,
            Err(_) => {
                crate::platform::console::log_event("FTP", "MLSD 命令不受支援或失敗，改用 LIST 命令...");
                self.execute_data_command(&mut control, "LIST")?
            }
        };

        let mut final_data = Vec::new();
        data_stream
            .read_to_end(&mut final_data)
            .map_err(|e| format!("讀取目錄列表失敗: {}", e))?;
        drop(data_stream);

        let _ = control.read_response();

        // Decode with the site's configured charset (GBK/Big5 servers produce mojibake under UTF-8).
        let text = decode_listing(&final_data, &self.options);
        let mut results = Vec::new();
        for line in text.lines() {
            if let Some(entry) = parse_listing_line(line) {
                results.push(entry);
            }
        }

        crate::platform::console::log_event(
            "FTP",
            &format!("目錄 listing 完成 ('{}')，共解析 {} 個項目。", resolved_dir, results.len()),
        );

        Ok((resolved_dir, results))
    }

    /// Recursively lists all files and folders under `base_dir`, returning `(relative_path, entry)`.
    pub fn list_directory_recursive(
        &self,
        base_dir: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, FtpRemoteEntry)>, String> {
        let mut all_items = Vec::new();
        let start = base_dir.trim_end_matches(['/', '\\']).to_string();
        let mut stack = vec![start];

        while let Some(current_dir) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled by user".to_string());
            }

            let search_spec = if current_dir.is_empty() {
                "/".to_string()
            } else {
                format!("{}/", current_dir)
            };
            let entries = self.list_directory(&search_spec)?;

            for entry in entries {
                let full_rel = if current_dir.is_empty() || current_dir == "/" {
                    entry.name.clone()
                } else {
                    format!("{}/{}", current_dir, entry.name)
                };

                if entry.is_directory {
                    stack.push(full_rel.clone());
                }
                all_items.push((full_rel, entry));
            }
        }

        Ok(all_items)
    }

    /// Creates a single directory on the remote FTP host.
    pub fn create_directory(&self, remote_dir: &str) -> Result<(), String> {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let (code, resp) = control.execute(&format!("MKD {}", remote_dir))?;
        if code == 257 || code == 250 || code == 200 {
            Ok(())
        } else {
            Err(format!("MKD failed (code {}): {}", code, resp))
        }
    }

    /// Creates a remote directory and all parent directories recursively.
    pub fn create_directory_all(&self, remote_dir: &str) -> Result<(), String> {
        let clean = remote_dir.replace('\\', "/");
        let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
        let mut current = if clean.starts_with('/') {
            "/".to_string()
        } else {
            String::new()
        };

        for part in parts {
            if current.is_empty() || current == "/" {
                current = format!("{}{}", current, part);
            } else {
                current = format!("{}/{}", current, part);
            }
            let _ = self.create_directory(&current);
        }
        Ok(())
    }

    /// Removes a directory from the remote FTP host.
    pub fn remove_directory(&self, remote_dir: &str) -> Result<(), String> {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let (code, resp) = control.execute(&format!("RMD {}", remote_dir))?;
        if code == 250 || code == 200 {
            Ok(())
        } else {
            Err(format!("RMD failed (code {}): {}", code, resp))
        }
    }

    /// Deletes a file on the remote FTP host.
    pub fn delete_file(&self, remote_path: &str) -> Result<(), String> {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let (code, resp) = control.execute(&format!("DELE {}", remote_path))?;
        if code == 250 || code == 200 {
            Ok(())
        } else {
            Err(format!("DELE failed (code {}): {}", code, resp))
        }
    }

    /// Renames or moves a file on the remote FTP host.
    pub fn rename_file(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let (code1, resp1) = control.execute(&format!("RNFR {}", old_path))?;
        if code1 != 350 {
            return Err(format!("RNFR failed (code {}): {}", code1, resp1));
        }
        let (code2, resp2) = control.execute(&format!("RNTO {}", new_path))?;
        if code2 == 250 || code2 == 200 {
            Ok(())
        } else {
            Err(format!("RNTO failed (code {}): {}", code2, resp2))
        }
    }

    /// Downloads a remote file to a local destination with streaming progress, pause, and cancellation.
    pub fn download_file_streaming<F>(
        &self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
        pause_handle: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let mut data_stream =
            self.execute_data_command(&mut control, &format!("RETR {}", remote_path))?;

        if let Some(parent) = std::path::Path::new(local_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let mut out = std::fs::File::create(local_path)
            .map_err(|e| format!("Cannot create local file {}: {}", local_path, e))?;

        // Buffer size comes from the site settings (64 KB - 16 MB), not a hard-coded 64 KB.
        let mut buffer = vec![0u8; self.options.buffer_bytes()];
        let mut total_bytes = 0u64;

        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(out);
                drop(data_stream);
                let _ = std::fs::remove_file(local_path);
                return Err("Operation cancelled".to_string());
            }

            if let Some(pause) = pause_handle {
                if !pause.is_invalid() {
                    while !cancel.load(Ordering::SeqCst) {
                        let r = unsafe { WaitForSingleObject(pause, 50) };
                        if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                            break;
                        }
                    }
                    if cancel.load(Ordering::SeqCst) {
                        drop(out);
                        drop(data_stream);
                        let _ = std::fs::remove_file(local_path);
                        return Err("Operation cancelled".to_string());
                    }
                }
            }

            let bytes_read = match data_stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    drop(out);
                    drop(data_stream);
                    let _ = std::fs::remove_file(local_path);
                    return Err(format!("Error reading from FTP socket: {}", e));
                }
            };

            if let Err(e) = out.write_all(&buffer[..bytes_read]) {
                drop(out);
                drop(data_stream);
                let _ = std::fs::remove_file(local_path);
                return Err(format!("Error writing local file: {}", e));
            }
            total_bytes += bytes_read as u64;
            on_progress(total_bytes);
        }

        if let Err(e) = out.flush() {
            drop(out);
            drop(data_stream);
            let _ = std::fs::remove_file(local_path);
            return Err(format!("Error flushing local file: {}", e));
        }
        drop(out);
        drop(data_stream);

        let (finish_code, finish_resp) = control.read_response()?;
        if finish_code != 226 && finish_code != 250 {
            let _ = std::fs::remove_file(local_path);
            return Err(format!(
                "RETR transfer finish failed (code {}): {}",
                finish_code, finish_resp
            ));
        }

        Ok(total_bytes)
    }

    /// Uploads a local file to a remote destination with streaming progress, pause, and cancellation.
    pub fn upload_file_streaming<F>(
        &self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
        pause_handle: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(idx) = remote_path.rfind('/') {
            let parent_dir = &remote_path[..idx];
            if !parent_dir.is_empty() {
                let _ = self.create_directory_all(parent_dir);
            }
        }

        let mut src = std::fs::File::open(local_path)
            .map_err(|e| format!("Cannot open local file {}: {}", local_path, e))?;

        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let mut data_stream = self.execute_data_command(&mut control, &format!("STOR {}", remote_path))?;

        // Buffer size comes from the site settings (64 KB - 16 MB), not a hard-coded 64 KB.
        let mut buffer = vec![0u8; self.options.buffer_bytes()];
        let mut total_bytes = 0u64;

        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(data_stream);
                return Err("Operation cancelled".to_string());
            }

            if let Some(pause) = pause_handle {
                if !pause.is_invalid() {
                    while !cancel.load(Ordering::SeqCst) {
                        let r = unsafe { WaitForSingleObject(pause, 50) };
                        if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                            break;
                        }
                    }
                }
            }

            let bytes_read = match src.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    drop(data_stream);
                    return Err(format!("Error reading local file: {}", e));
                }
            };

            // Write in <=128 KB slices so progress/speed/ETA updates stay smooth even with large
            // site buffer sizes (e.g. 4-16 MB) over WAN links.
            let mut written = 0usize;
            while written < bytes_read {
                if cancel.load(Ordering::SeqCst) {
                    drop(data_stream);
                    return Err("Operation cancelled".to_string());
                }
                let end = (written + 128 * 1024).min(bytes_read);
                data_stream
                    .write_all(&buffer[written..end])
                    .map_err(|e| format!("Error writing to FTP socket: {}", e))?;
                let slice_len = (end - written) as u64;
                written = end;
                total_bytes += slice_len;
                on_progress(total_bytes);
            }
        }

        crate::platform::console::log_event(
            "FTP",
            &format!("上傳資料寫入完成 ({} bytes)，正在關閉資料連線並等待伺服器確認...", total_bytes),
        );

        data_stream.finish_upload().map_err(|e| {
            let msg = format!("Error finishing FTP data connection: {}", e);
            crate::platform::console::log_event("FTP-ERROR", &msg);
            msg
        })?;

        let (finish_code, finish_resp) = control.read_response().map_err(|e| {
            crate::platform::console::log_event("FTP-ERROR", &format!("等待 STOR 完成回應失敗: {}", e));
            e
        })?;
        if finish_code != 226 && finish_code != 250 {
            let msg = format!(
                "STOR transfer finish failed (code {}): {}",
                finish_code, finish_resp
            );
            crate::platform::console::log_event("FTP-ERROR", &msg);
            return Err(msg);
        }

        Ok(total_bytes)
    }

    fn read_small_remote_file(
        &self,
        control: &mut FtpControl,
        remote_path: &str,
        max_bytes: usize,
    ) -> Option<String> {
        let mut data_stream = self
            .execute_data_command(control, &format!("RETR {}", remote_path))
            .ok()?;
        let mut out = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            match data_stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(max_bytes.saturating_sub(out.len()));
                    out.extend_from_slice(&chunk[..take]);
                    if out.len() >= max_bytes {
                        break;
                    }
                }
                Err(_) => {
                    drop(data_stream);
                    let _ = control.read_response();
                    return None;
                }
            }
        }
        drop(data_stream);
        let (code, _) = control.read_response().ok()?;
        if code == 226 || code == 250 {
            String::from_utf8(out).ok()
        } else {
            None
        }
    }

    fn write_small_remote_file(
        &self,
        control: &mut FtpControl,
        remote_path: &str,
        content: &[u8],
    ) -> Result<(), String> {
        let mut data_stream =
            self.execute_data_command(control, &format!("STOR {}", remote_path))?;
        data_stream
            .write_all(content)
            .map_err(|e| format!("Error writing FTP marker {}: {}", remote_path, e))?;
        data_stream
            .finish_upload()
            .map_err(|e| format!("Error finishing FTP marker {}: {}", remote_path, e))?;
        let (code, resp) = control.read_response()?;
        if code != 226 && code != 250 {
            return Err(format!(
                "FTP marker STOR failed (code {}): {}",
                code, resp
            ));
        }
        Ok(())
    }

    /// Resumable upload using a remote `<name>.scpart` sidecar + RFC 3659 `SIZE` + RFC 959 `REST`.
    ///
    /// Only resumes via `REST` when a remote `<remote_path>.scpart` sidecar exists and matches
    /// the local file's `(size, mtime_secs)`. Otherwise uploads from byte 0 so a pre-existing,
    /// unrelated smaller file on the server is never silently appended to. A rejected `REST` is
    /// still an explicit error.
    pub fn resume_upload_streaming<F>(
        &self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
        pause_handle: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(idx) = remote_path.rfind('/') {
            let parent_dir = &remote_path[..idx];
            if !parent_dir.is_empty() {
                let _ = self.create_directory_all(parent_dir);
            }
        }

        let mut src = std::fs::File::open(local_path)
            .map_err(|e| format!("Cannot open local file {}: {}", local_path, e))?;
        let meta = src.metadata().ok();
        let local_len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let local_mtime_secs = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let marker_path = scpart_marker_path(remote_path);
        let expected_marker = format_scpart_marker(local_len, local_mtime_secs);

        let mut control = self.control.lock().map_err(|e| e.to_string())?;
        let _ = control.execute("TYPE I");

        // Only trust remote SIZE for REST when our .scpart sidecar confirms the remote file
        // is an interrupted SuperCopy upload of this exact local file.
        let marker_matches = self
            .read_small_remote_file(&mut control, &marker_path, 512)
            .and_then(|text| parse_scpart_marker(&text))
            .map(|(sz, mt)| sz == local_len && mt == local_mtime_secs)
            .unwrap_or(false);

        let offset = if marker_matches {
            match control.execute(&format!("SIZE {}", remote_path)) {
                Ok((213, response)) => parse_ftp_size_response(&response)
                    .unwrap_or(0)
                    .min(local_len),
                // SIZE unsupported/absent: start from zero.
                _ => 0,
            }
        } else {
            0
        };

        if !marker_matches {
            if let Err(err) = self.write_small_remote_file(
                &mut control,
                &marker_path,
                expected_marker.as_bytes(),
            ) {
                crate::platform::console::log_event(
                    "FTP",
                    &format!("Could not write resume marker {}: {}", marker_path, err),
                );
            }
        }

        if offset > 0 {
            use std::io::{Seek, SeekFrom};
            src.seek(SeekFrom::Start(offset))
                .map_err(|e| format!("Cannot seek local file {}: {}", local_path, e))?;
            let (code, response) = control.execute(&format!("REST {}", offset))?;
            if code != 350 {
                return Err(format!(
                    "FTP server rejected REST {} (code {}): {}",
                    offset, code, response
                ));
            }
        }

        let mut data_stream =
            self.execute_data_command(&mut control, &format!("STOR {}", remote_path))?;
        let mut buffer = vec![0u8; self.options.buffer_bytes()];
        let mut sent = 0u64;

        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(data_stream);
                return Err("Operation cancelled".to_string());
            }
            if let Some(pause) = pause_handle {
                if !pause.is_invalid() {
                    while !cancel.load(Ordering::SeqCst) {
                        let r = unsafe { WaitForSingleObject(pause, 50) };
                        if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                            break;
                        }
                    }
                }
            }
            let bytes_read = match src.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    drop(data_stream);
                    return Err(format!("Error reading local file: {}", e));
                }
            };
            data_stream
                .write_all(&buffer[..bytes_read])
                .map_err(|e| format!("Error writing to FTP socket: {}", e))?;
            sent += bytes_read as u64;
            on_progress(offset + sent);
        }

        data_stream.finish_upload().map_err(|e| {
            let msg = format!("Error finishing FTP data connection: {}", e);
            crate::platform::console::log_event("FTP-ERROR", &msg);
            msg
        })?;
        let (finish_code, finish_resp) = control.read_response().map_err(|e| {
            crate::platform::console::log_event("FTP-ERROR", &format!("等待 STOR 完成回應失敗: {}", e));
            e
        })?;
        if finish_code != 226 && finish_code != 250 {
            return Err(format!(
                "STOR transfer finish failed (code {}): {}",
                finish_code, finish_resp
            ));
        }
        // Upload completed cleanly: remove the .scpart sidecar marker (best-effort).
        let _ = control.execute(&format!("DELE {}", marker_path));
        Ok(offset + sent)
    }

    /// Basic download helper without progress callback.
    pub fn download_file(
        &self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.download_file_streaming(remote_path, local_path, cancel, None, |_| {})
    }

    /// Basic upload helper without progress callback.
    pub fn upload_file(
        &self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.upload_file_streaming(local_path, remote_path, cancel, None, |_| {})
    }
}

impl<'a> Drop for FtpSession<'a> {
    fn drop(&mut self) {
        if let Ok(mut control) = self.control.lock() {
            let _ = control.send_command("QUIT");
        }
    }
}

#[cfg(test)]
mod resume_marker_tests {
    use super::*;

    #[test]
    fn scpart_marker_round_trip_and_rejects_invalid() {
        assert_eq!(scpart_marker_path("/uploads/video.mp4"), "/uploads/video.mp4.scpart");
        let text = format_scpart_marker(1_073_741_824, 1_732_000_000);
        assert_eq!(parse_scpart_marker(&text), Some((1_073_741_824, 1_732_000_000)));
        assert_eq!(parse_scpart_marker("size=10\nmtime=20\n"), None);
        assert_eq!(parse_scpart_marker("supercopy-resume-v1\nsize=abc\nmtime=1\n"), None);
    }
}
