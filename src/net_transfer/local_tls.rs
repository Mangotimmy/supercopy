//! Zero-dependency native Windows Schannel + Crypt32 self-signed local TLS server & client
//! for LocalSend v2 (`https`) interoperability.
//!
//! Dynamically loads `advapi32.dll`, `crypt32.dll`, and `secur32.dll` via `LoadLibraryW` +
//! `GetProcAddress` so Windows 7 SP1 startup imports remain 100% clean.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{GetLastError, HMODULE, SYSTEMTIME};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetSystemTime;

use crate::core::path_utils::to_wide;
use crate::core::remote::ftp::{SchannelStream, TlsRange};
use crate::core::remote::ssh::cng;

// --- Win32 CryptoAPI / Crypt32 / SSPI Schannel raw ABI ---

const PROV_RSA_AES: u32 = 24;
const CRYPT_NEWKEYSET: u32 = 0x0000_0008;
const CRYPT_EXPORTABLE: u32 = 0x0000_0001;
const AT_KEYEXCHANGE: u32 = 1;
const X509_ASN_ENCODING: u32 = 0x0000_0001;
const CERT_X500_NAME_STR: u32 = 3;

const SECPKG_CRED_INBOUND: u32 = 0x0000_0001;
const SCHANNEL_CRED_VERSION: u32 = 4;
const SCH_CRED_NO_SYSTEM_MAPPER: u32 = 0x0000_0002;
const SCH_CRED_IGNORE_NO_REVOCATION_CHECK: u32 = 0x0000_0080;
const SCH_CRED_IGNORE_REVOCATION_OFFLINE: u32 = 0x0000_0100;

const ASC_REQ_SEQUENCE_DETECT: u32 = 0x0000_0008;
const ASC_REQ_REPLAY_DETECT: u32 = 0x0000_0004;
const ASC_REQ_CONFIDENTIALITY: u32 = 0x0000_0010;
const ASC_REQ_EXTENDED_ERROR: u32 = 0x0000_8000;
const ASC_REQ_STREAM: u32 = 0x0001_0000;

const SECBUFFER_VERSION: u32 = 0;
const SECBUFFER_EMPTY: u32 = 0;
const SECBUFFER_DATA: u32 = 1;
const SECBUFFER_TOKEN: u32 = 2;
const SECBUFFER_EXTRA: u32 = 5;
const SECBUFFER_STREAM_TRAILER: u32 = 6;
const SECBUFFER_STREAM_HEADER: u32 = 7;

const SECPKG_ATTR_STREAM_SIZES: u32 = 4;

const SEC_E_OK: i32 = 0;
const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312_u32 as i32;
const SEC_E_INCOMPLETE_MESSAGE: i32 = 0x8009_0318_u32 as i32;
const SEC_I_CONTEXT_EXPIRED: i32 = 0x0009_0317_u32 as i32;
const SEC_I_RENEGOTIATE: i32 = 0x0009_0321_u32 as i32;

const SECURITY_NATIVE_DREP: u32 = 0x0000_0010;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SecHandle {
    dw_lower: usize,
    dw_upper: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SecBuffer {
    cb_buffer: u32,
    buffer_type: u32,
    pv_buffer: *mut c_void,
}

#[repr(C)]
struct SecBufferDesc {
    ul_version: u32,
    c_buffers: u32,
    p_buffers: *mut SecBuffer,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SecPkgContextStreamSizes {
    cb_header: u32,
    cb_trailer: u32,
    cb_maximum_message: u32,
    c_buffers: u32,
    cb_block_size: u32,
}

#[repr(C)]
struct CryptoapiBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[repr(C)]
struct CryptKeyProvInfo {
    pwsz_container_name: *const u16,
    pwsz_prov_name: *const u16,
    dw_prov_type: u32,
    dw_flags: u32,
    c_prov_param: u32,
    rg_prov_param: *mut c_void,
    dw_key_spec: u32,
}

#[repr(C)]
struct CryptAlgorithmIdentifier {
    psz_obj_id: *const u8,
    parameters: CryptoapiBlob,
}

#[repr(C)]
struct CertContext {
    dw_cert_encoding_type: u32,
    pb_cert_encoded: *const u8,
    cb_cert_encoded: u32,
    p_cert_info: *mut c_void,
    h_cert_store: *mut c_void,
}

#[repr(C)]
struct SchannelCred {
    dw_version: u32,
    c_creds: u32,
    pa_cred: *const *const CertContext,
    h_root_store: *mut c_void,
    c_mappers: u32,
    aph_mappers: *mut c_void,
    c_supported_algs: u32,
    palg_supported_algs: *mut u32,
    grbit_enabled_protocols: u32,
    dw_minimum_cipher_strength: u32,
    dw_maximum_cipher_strength: u32,
    dw_session_lifespan: u32,
    dw_flags: u32,
    dw_cred_format: u32,
}

type FnCryptAcquireContextW = unsafe extern "system" fn(
    *mut usize,
    *const u16,
    *const u16,
    u32,
    u32,
) -> i32;
type FnCryptGenKey = unsafe extern "system" fn(usize, u32, u32, *mut usize) -> i32;
type FnCryptDestroyKey = unsafe extern "system" fn(usize) -> i32;
type FnCryptReleaseContext = unsafe extern "system" fn(usize, u32) -> i32;

type FnCertStrToNameW = unsafe extern "system" fn(
    u32,
    *const u16,
    u32,
    *mut c_void,
    *mut u8,
    *mut u32,
    *mut *const u16,
) -> i32;
type FnCertCreateSelfSignedCertificate = unsafe extern "system" fn(
    usize,
    *const CryptoapiBlob,
    u32,
    *const CryptKeyProvInfo,
    *const CryptAlgorithmIdentifier,
    *const SYSTEMTIME,
    *const SYSTEMTIME,
    *mut c_void,
) -> *const CertContext;
type FnCertFreeCertificateContext = unsafe extern "system" fn(*const CertContext) -> i32;

type FnAcquireCredentialsHandleW = unsafe extern "system" fn(
    *const u16,
    *const u16,
    u32,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut SecHandle,
    *mut i64,
) -> i32;
type FnFreeCredentialsHandle = unsafe extern "system" fn(*mut SecHandle) -> i32;
type FnAcceptSecurityContext = unsafe extern "system" fn(
    *mut SecHandle,
    *mut SecHandle,
    *mut SecBufferDesc,
    u32,
    u32,
    *mut SecHandle,
    *mut SecBufferDesc,
    *mut u32,
    *mut i64,
) -> i32;
type FnDeleteSecurityContext = unsafe extern "system" fn(*mut SecHandle) -> i32;
type FnQueryContextAttributesW = unsafe extern "system" fn(*mut SecHandle, u32, *mut c_void) -> i32;
type FnEncryptMessage = unsafe extern "system" fn(*mut SecHandle, u32, *mut SecBufferDesc, u32) -> i32;
type FnDecryptMessage = unsafe extern "system" fn(*mut SecHandle, *mut SecBufferDesc, u32, *mut u32) -> i32;

#[derive(Clone, Copy)]
struct NativeApis {
    crypt_acquire_context: FnCryptAcquireContextW,
    crypt_gen_key: FnCryptGenKey,
    crypt_destroy_key: FnCryptDestroyKey,
    crypt_release_context: FnCryptReleaseContext,
    cert_str_to_name: FnCertStrToNameW,
    cert_create_self_signed: FnCertCreateSelfSignedCertificate,
    cert_free_context: FnCertFreeCertificateContext,
    acquire_creds: FnAcquireCredentialsHandleW,
    free_creds: FnFreeCredentialsHandle,
    accept_ctx: FnAcceptSecurityContext,
    delete_ctx: FnDeleteSecurityContext,
    query_ctx: FnQueryContextAttributesW,
    encrypt_msg: FnEncryptMessage,
    decrypt_msg: FnDecryptMessage,
}

unsafe fn load_sym<T: Copy>(module: HMODULE, name: &[u8]) -> Result<T, String> {
    let addr = GetProcAddress(module, PCSTR::from_raw(name.as_ptr()))
        .ok_or_else(|| format!("missing Win32 symbol {:?}", std::str::from_utf8(name)))?;
    Ok(std::mem::transmute_copy(&addr))
}

fn load_native_apis() -> Result<NativeApis, String> {
    unsafe {
        let advapi = LoadLibraryW(PCWSTR::from_raw(to_wide("advapi32.dll").as_ptr()))
            .map_err(|e| format!("LoadLibraryW(advapi32.dll): {e}"))?;
        let crypt32 = LoadLibraryW(PCWSTR::from_raw(to_wide("crypt32.dll").as_ptr()))
            .map_err(|e| format!("LoadLibraryW(crypt32.dll): {e}"))?;
        let secur32 = LoadLibraryW(PCWSTR::from_raw(to_wide("secur32.dll").as_ptr()))
            .map_err(|e| format!("LoadLibraryW(secur32.dll): {e}"))?;
        Ok(NativeApis {
            crypt_acquire_context: load_sym(advapi, b"CryptAcquireContextW\0")?,
            crypt_gen_key: load_sym(advapi, b"CryptGenKey\0")?,
            crypt_destroy_key: load_sym(advapi, b"CryptDestroyKey\0")?,
            crypt_release_context: load_sym(advapi, b"CryptReleaseContext\0")?,
            cert_str_to_name: load_sym(crypt32, b"CertStrToNameW\0")?,
            cert_create_self_signed: load_sym(crypt32, b"CertCreateSelfSignCertificate\0")?,
            cert_free_context: load_sym(crypt32, b"CertFreeCertificateContext\0")?,
            acquire_creds: load_sym(secur32, b"AcquireCredentialsHandleW\0")?,
            free_creds: load_sym(secur32, b"FreeCredentialsHandle\0")?,
            accept_ctx: load_sym(secur32, b"AcceptSecurityContext\0")?,
            delete_ctx: load_sym(secur32, b"DeleteSecurityContext\0")?,
            query_ctx: load_sym(secur32, b"QueryContextAttributesW\0")?,
            encrypt_msg: load_sym(secur32, b"EncryptMessage\0")?,
            decrypt_msg: load_sym(secur32, b"DecryptMessage\0")?,
        })
    }
}

struct ServerCredInner {
    apis: NativeApis,
    cert_ctx: *const CertContext,
    cred_handle: SecHandle,
    fingerprint_sha256_hex: String,
}

// SAFETY: Schannel server credential handles and PCCERT_CONTEXT are thread-safe for concurrent
// `AcceptSecurityContext` calls on separate connections and are freed exactly once on Drop.
unsafe impl Send for ServerCredInner {}
unsafe impl Sync for ServerCredInner {}

impl Drop for ServerCredInner {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.apis.free_creds)(&mut self.cred_handle);
            if !self.cert_ctx.is_null() {
                let _ = (self.apis.cert_free_context)(self.cert_ctx);
            }
        }
    }
}

/// Thread-safe Schannel TLS server acceptor backed by a Windows self-signed RSA-2048 X.509 cert.
#[derive(Clone)]
pub struct LocalTlsAcceptor {
    inner: Arc<ServerCredInner>,
}

impl LocalTlsAcceptor {
    /// Creates (or reuses) a self-signed RSA-2048 SHA-256 certificate in the current user's
    /// Windows CryptoAPI container and acquires an inbound Schannel TLS credential.
    pub fn new(container_name: &str, subject_cn: &str) -> Result<Self, String> {
        let apis = load_native_apis()?;
        let prov_name = to_wide("Microsoft Enhanced RSA and AES Cryptographic Provider");
        let container_w = to_wide(container_name);

        let mut h_prov: usize = 0;
        let acquired = unsafe {
            (apis.crypt_acquire_context)(
                &mut h_prov,
                container_w.as_ptr(),
                prov_name.as_ptr(),
                PROV_RSA_AES,
                0,
            )
        };
        let mut need_gen = false;
        if acquired == 0 {
            let created = unsafe {
                (apis.crypt_acquire_context)(
                    &mut h_prov,
                    container_w.as_ptr(),
                    prov_name.as_ptr(),
                    PROV_RSA_AES,
                    CRYPT_NEWKEYSET,
                )
            };
            if created == 0 {
                let err = unsafe { GetLastError().0 };
                return Err(format!("CryptAcquireContextW failed (0x{err:08X})"));
            }
            need_gen = true;
        }

        if need_gen {
            let mut h_key: usize = 0;
            let gen_ok = unsafe {
                (apis.crypt_gen_key)(
                    h_prov,
                    AT_KEYEXCHANGE,
                    (2048u32 << 16) | CRYPT_EXPORTABLE,
                    &mut h_key,
                )
            };
            if gen_ok == 0 {
                let err = unsafe { GetLastError().0 };
                unsafe {
                    let _ = (apis.crypt_release_context)(h_prov, 0);
                }
                return Err(format!("CryptGenKey(RSA-2048) failed (0x{err:08X})"));
            }
            unsafe {
                let _ = (apis.crypt_destroy_key)(h_key);
            }
        }

        let subject_str = to_wide(&format!("CN={subject_cn}"));
        let mut encoded_len = 0u32;
        let ok_len = unsafe {
            (apis.cert_str_to_name)(
                X509_ASN_ENCODING,
                subject_str.as_ptr(),
                CERT_X500_NAME_STR,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut encoded_len,
                std::ptr::null_mut(),
            )
        };
        if ok_len == 0 || encoded_len == 0 {
            unsafe {
                let _ = (apis.crypt_release_context)(h_prov, 0);
            }
            return Err("CertStrToNameW size query failed".to_owned());
        }
        let mut subject_buf = vec![0u8; encoded_len as usize];
        let ok_enc = unsafe {
            (apis.cert_str_to_name)(
                X509_ASN_ENCODING,
                subject_str.as_ptr(),
                CERT_X500_NAME_STR,
                std::ptr::null_mut(),
                subject_buf.as_mut_ptr(),
                &mut encoded_len,
                std::ptr::null_mut(),
            )
        };
        if ok_enc == 0 {
            unsafe {
                let _ = (apis.crypt_release_context)(h_prov, 0);
            }
            return Err("CertStrToNameW encode failed".to_owned());
        }

        let subject_blob = CryptoapiBlob {
            cb_data: encoded_len,
            pb_data: subject_buf.as_mut_ptr(),
        };
        let kpi = CryptKeyProvInfo {
            pwsz_container_name: container_w.as_ptr(),
            pwsz_prov_name: prov_name.as_ptr(),
            dw_prov_type: PROV_RSA_AES,
            dw_flags: 0,
            c_prov_param: 0,
            rg_prov_param: std::ptr::null_mut(),
            dw_key_spec: AT_KEYEXCHANGE,
        };
        // OID 1.2.840.113549.1.1.11 = sha256WithRSAEncryption
        let oid_sha256_rsa = b"1.2.840.113549.1.1.11\0";
        let sig_alg = CryptAlgorithmIdentifier {
            psz_obj_id: oid_sha256_rsa.as_ptr(),
            parameters: CryptoapiBlob {
                cb_data: 0,
                pb_data: std::ptr::null_mut(),
            },
        };
        let start_time = unsafe { GetSystemTime() };
        let mut end_time = start_time;
        end_time.wYear = end_time.wYear.saturating_add(2);

        let cert_ctx = unsafe {
            (apis.cert_create_self_signed)(
                h_prov,
                &subject_blob,
                0,
                &kpi,
                &sig_alg,
                &start_time,
                &end_time,
                std::ptr::null_mut(),
            )
        };
        unsafe {
            let _ = (apis.crypt_release_context)(h_prov, 0);
        }
        if cert_ctx.is_null() {
            let err = unsafe { GetLastError().0 };
            return Err(format!("CertCreateSelfSignedCertificate failed (0x{err:08X})"));
        }

        let der_bytes = unsafe {
            let c = &*cert_ctx;
            std::slice::from_raw_parts(c.pb_cert_encoded, c.cb_cert_encoded as usize)
        };
        let hash = cng::sha256(&[der_bytes])?;
        let fingerprint_sha256_hex = hash
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>();

        let cert_ptr_arr = [cert_ctx];
        let mut schannel_cred = SchannelCred {
            dw_version: SCHANNEL_CRED_VERSION,
            c_creds: 1,
            pa_cred: cert_ptr_arr.as_ptr(),
            h_root_store: std::ptr::null_mut(),
            c_mappers: 0,
            aph_mappers: std::ptr::null_mut(),
            c_supported_algs: 0,
            palg_supported_algs: std::ptr::null_mut(),
            grbit_enabled_protocols: 0,
            dw_minimum_cipher_strength: 0,
            dw_maximum_cipher_strength: 0,
            dw_session_lifespan: 0,
            dw_flags: SCH_CRED_NO_SYSTEM_MAPPER
                | SCH_CRED_IGNORE_NO_REVOCATION_CHECK
                | SCH_CRED_IGNORE_REVOCATION_OFFLINE,
            dw_cred_format: 0,
        };
        let pkg_name = to_wide("Microsoft Unified Security Protocol Provider");
        let mut cred_handle = SecHandle::default();
        let mut expiry = 0i64;
        let status = unsafe {
            (apis.acquire_creds)(
                std::ptr::null(),
                pkg_name.as_ptr(),
                SECPKG_CRED_INBOUND,
                std::ptr::null_mut(),
                &mut schannel_cred as *mut _ as *mut c_void,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut cred_handle,
                &mut expiry,
            )
        };
        if status != SEC_E_OK {
            unsafe {
                let _ = (apis.cert_free_context)(cert_ctx);
            }
            return Err(format!(
                "AcquireCredentialsHandleW(INBOUND) failed (0x{:08X})",
                status as u32
            ));
        }

        Ok(Self {
            inner: Arc::new(ServerCredInner {
                apis,
                cert_ctx,
                cred_handle,
                fingerprint_sha256_hex,
            }),
        })
    }

    /// Uppercase hex SHA-256 fingerprint of this server's X.509 DER certificate.
    pub fn fingerprint(&self) -> &str {
        &self.inner.fingerprint_sha256_hex
    }

    /// Completes a TLS server handshake on an incoming `TcpStream`.
    pub fn accept(&self, mut stream: TcpStream) -> Result<LocalTlsServerStream, String> {
        let apis = self.inner.apis;
        let mut cred = self.inner.cred_handle;
        let mut ctx = SecHandle::default();
        let mut has_ctx = false;
        let mut in_buf: Vec<u8> = Vec::with_capacity(8192);
        let mut out_token = vec![0u8; 16384];
        let req_flags = ASC_REQ_SEQUENCE_DETECT
            | ASC_REQ_REPLAY_DETECT
            | ASC_REQ_CONFIDENTIALITY
            | ASC_REQ_EXTENDED_ERROR
            | ASC_REQ_STREAM;

        loop {
            if in_buf.is_empty() {
                let mut tmp = [0u8; 4096];
                let n = stream
                    .read(&mut tmp)
                    .map_err(|e| format!("TLS accept read failed: {e}"))?;
                if n == 0 {
                    if has_ctx {
                        unsafe {
                            let _ = (apis.delete_ctx)(&mut ctx);
                        }
                    }
                    return Err("TLS accept EOF during handshake".to_owned());
                }
                in_buf.extend_from_slice(&tmp[..n]);
            }

            let mut in_sec = [
                SecBuffer {
                    cb_buffer: in_buf.len() as u32,
                    buffer_type: SECBUFFER_TOKEN,
                    pv_buffer: in_buf.as_mut_ptr() as *mut c_void,
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: std::ptr::null_mut(),
                },
            ];
            let mut in_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 2,
                p_buffers: in_sec.as_mut_ptr(),
            };

            let mut out_sec = SecBuffer {
                cb_buffer: out_token.len() as u32,
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: out_token.as_mut_ptr() as *mut c_void,
            };
            let mut out_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 1,
                p_buffers: &mut out_sec,
            };

            let mut attrs = 0u32;
            let mut expiry = 0i64;
            let status = unsafe {
                (apis.accept_ctx)(
                    &mut cred,
                    if has_ctx { &mut ctx } else { std::ptr::null_mut() },
                    &mut in_desc,
                    req_flags,
                    SECURITY_NATIVE_DREP,
                    &mut ctx,
                    &mut out_desc,
                    &mut attrs,
                    &mut expiry,
                )
            };

            if status == SEC_E_INCOMPLETE_MESSAGE {
                let mut tmp = [0u8; 4096];
                let n = stream
                    .read(&mut tmp)
                    .map_err(|e| format!("TLS accept read more failed: {e}"))?;
                if n == 0 {
                    if has_ctx {
                        unsafe {
                            let _ = (apis.delete_ctx)(&mut ctx);
                        }
                    }
                    return Err("TLS accept truncated client hello".to_owned());
                }
                in_buf.extend_from_slice(&tmp[..n]);
                continue;
            }

            if status != SEC_E_OK && status != SEC_I_CONTINUE_NEEDED {
                if has_ctx {
                    unsafe {
                        let _ = (apis.delete_ctx)(&mut ctx);
                    }
                }
                return Err(format!(
                    "AcceptSecurityContext failed (0x{:08X})",
                    status as u32
                ));
            }
            has_ctx = true;

            if out_sec.cb_buffer > 0 {
                if let Err(e) = stream.write_all(&out_token[..out_sec.cb_buffer as usize]) {
                    unsafe {
                        let _ = (apis.delete_ctx)(&mut ctx);
                    }
                    return Err(format!("TLS accept write failed: {e}"));
                }
                let _ = stream.flush();
            }

            if in_sec[1].buffer_type == SECBUFFER_EXTRA && in_sec[1].cb_buffer > 0 {
                let extra = in_sec[1].cb_buffer as usize;
                let keep_from = in_buf.len().saturating_sub(extra);
                in_buf.drain(..keep_from);
            } else {
                in_buf.clear();
            }

            if status == SEC_E_OK {
                break;
            }
        }

        let mut sizes = SecPkgContextStreamSizes::default();
        let q_status = unsafe {
            (apis.query_ctx)(
                &mut ctx,
                SECPKG_ATTR_STREAM_SIZES,
                &mut sizes as *mut _ as *mut c_void,
            )
        };
        if q_status != SEC_E_OK {
            unsafe {
                let _ = (apis.delete_ctx)(&mut ctx);
            }
            return Err(format!(
                "QueryContextAttributesW(STREAM_SIZES) failed (0x{:08X})",
                q_status as u32
            ));
        }

        Ok(LocalTlsServerStream {
            stream,
            _cred: Arc::clone(&self.inner),
            apis,
            ctx,
            sizes,
            incoming_encrypted: in_buf,
            incoming_decrypted: Vec::new(),
        })
    }
}

/// Active Schannel TLS server stream implementing standard [`Read`] + [`Write`].
pub struct LocalTlsServerStream {
    stream: TcpStream,
    _cred: Arc<ServerCredInner>,
    apis: NativeApis,
    ctx: SecHandle,
    sizes: SecPkgContextStreamSizes,
    incoming_encrypted: Vec<u8>,
    incoming_decrypted: Vec<u8>,
}

impl Drop for LocalTlsServerStream {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.apis.delete_ctx)(&mut self.ctx);
        }
    }
}

impl Read for LocalTlsServerStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.incoming_decrypted.is_empty() {
            let n = buf.len().min(self.incoming_decrypted.len());
            buf[..n].copy_from_slice(&self.incoming_decrypted[..n]);
            self.incoming_decrypted.drain(..n);
            return Ok(n);
        }

        loop {
            if self.incoming_encrypted.is_empty() {
                let mut tmp = [0u8; 8192];
                let n = self.stream.read(&mut tmp)?;
                if n == 0 {
                    return Ok(0);
                }
                self.incoming_encrypted.extend_from_slice(&tmp[..n]);
            }

            let mut buffers = [
                SecBuffer {
                    cb_buffer: self.incoming_encrypted.len() as u32,
                    buffer_type: SECBUFFER_DATA,
                    pv_buffer: self.incoming_encrypted.as_mut_ptr() as *mut c_void,
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: std::ptr::null_mut(),
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: std::ptr::null_mut(),
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: std::ptr::null_mut(),
                },
            ];
            let mut desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 4,
                p_buffers: buffers.as_mut_ptr(),
            };
            let status =
                unsafe { (self.apis.decrypt_msg)(&mut self.ctx, &mut desc, 0, std::ptr::null_mut()) };

            if status == SEC_E_INCOMPLETE_MESSAGE {
                let mut tmp = [0u8; 8192];
                let n = self.stream.read(&mut tmp)?;
                if n == 0 {
                    return Ok(0);
                }
                self.incoming_encrypted.extend_from_slice(&tmp[..n]);
                continue;
            }
            if status == SEC_I_CONTEXT_EXPIRED {
                self.incoming_encrypted.clear();
                return Ok(0);
            }
            if status != SEC_E_OK && status != SEC_I_RENEGOTIATE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("DecryptMessage failed (0x{:08X})", status as u32),
                ));
            }

            let mut plain = Vec::new();
            let mut extra = Vec::new();
            for b in &buffers {
                if b.buffer_type == SECBUFFER_DATA && b.cb_buffer > 0 && !b.pv_buffer.is_null() {
                    let slice = unsafe {
                        std::slice::from_raw_parts(b.pv_buffer as *const u8, b.cb_buffer as usize)
                    };
                    plain.extend_from_slice(slice);
                } else if b.buffer_type == SECBUFFER_EXTRA
                    && b.cb_buffer > 0
                    && !b.pv_buffer.is_null()
                {
                    let slice = unsafe {
                        std::slice::from_raw_parts(b.pv_buffer as *const u8, b.cb_buffer as usize)
                    };
                    extra.extend_from_slice(slice);
                }
            }
            self.incoming_encrypted = extra;
            if !plain.is_empty() {
                let n = buf.len().min(plain.len());
                buf[..n].copy_from_slice(&plain[..n]);
                if plain.len() > n {
                    self.incoming_decrypted.extend_from_slice(&plain[n..]);
                }
                return Ok(n);
            }
        }
    }
}

impl Write for LocalTlsServerStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let max_msg = (self.sizes.cb_maximum_message as usize).max(1024);
        let chunk_len = buf.len().min(max_msg);
        let hdr = self.sizes.cb_header as usize;
        let trl = self.sizes.cb_trailer as usize;
        let mut frame = vec![0u8; hdr + chunk_len + trl];
        frame[hdr..hdr + chunk_len].copy_from_slice(&buf[..chunk_len]);

        let mut buffers = [
            SecBuffer {
                cb_buffer: hdr as u32,
                buffer_type: SECBUFFER_STREAM_HEADER,
                pv_buffer: frame.as_mut_ptr() as *mut c_void,
            },
            SecBuffer {
                cb_buffer: chunk_len as u32,
                buffer_type: SECBUFFER_DATA,
                pv_buffer: unsafe { frame.as_mut_ptr().add(hdr) as *mut c_void },
            },
            SecBuffer {
                cb_buffer: trl as u32,
                buffer_type: SECBUFFER_STREAM_TRAILER,
                pv_buffer: unsafe { frame.as_mut_ptr().add(hdr + chunk_len) as *mut c_void },
            },
            SecBuffer {
                cb_buffer: 0,
                buffer_type: SECBUFFER_EMPTY,
                pv_buffer: std::ptr::null_mut(),
            },
        ];
        let mut desc = SecBufferDesc {
            ul_version: SECBUFFER_VERSION,
            c_buffers: 4,
            p_buffers: buffers.as_mut_ptr(),
        };
        let status = unsafe { (self.apis.encrypt_msg)(&mut self.ctx, 0, &mut desc, 0) };
        if status != SEC_E_OK {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("EncryptMessage failed (0x{:08X})", status as u32),
            ));
        }
        let total = (buffers[0].cb_buffer + buffers[1].cb_buffer + buffers[2].cb_buffer) as usize;
        self.stream.write_all(&frame[..total])?;
        Ok(chunk_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Connects to a LocalSend HTTPS peer (self-signed cert permitted, matching LocalSend v2).
pub fn connect_local_tls_client(stream: TcpStream, host: &str) -> Result<SchannelStream, String> {
    SchannelStream::connect(stream, host, true, TlsRange::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn local_tls_self_signed_loopback_roundtrip() {
        let acceptor = LocalTlsAcceptor::new("SuperCopyLocalSendTlsTest", "SuperCopy-Test")
            .expect("self-signed TLS acceptor");
        assert_eq!(acceptor.fingerprint().len(), 64);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let acc_bg = acceptor.clone();
        let handle = std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let mut tls = acc_bg.accept(sock).expect("server TLS accept");
            let mut req = [0u8; 16];
            let n = tls.read(&mut req).unwrap();
            assert_eq!(&req[..n], b"PING_LOCALSEND");
            tls.write_all(b"PONG_TLS_OK").unwrap();
            tls.flush().unwrap();
        });

        let client_sock = TcpStream::connect(addr).unwrap();
        let mut client = connect_local_tls_client(client_sock, "localhost").expect("client TLS");
        client.write_all(b"PING_LOCALSEND").unwrap();
        client.flush().unwrap();
        let mut resp = [0u8; 32];
        let n = client.read(&mut resp).unwrap();
        assert_eq!(&resp[..n], b"PONG_TLS_OK");
        handle.join().unwrap();
    }
}
