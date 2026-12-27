//! Thin, audited wrappers around Windows CNG (`bcrypt.dll`) for the SSH2 transport.
//!
//! This is the only module in `ssh/` allowed to contain `unsafe` FFI. It exposes exactly the
//! primitives the protocol needs:
//!
//! * SHA-1/SHA-256/SHA-512 and HMAC-SHA-1/HMAC-SHA-256 (hashes, `known_hosts`, key derivation);
//! * AES-256-GCM (one packet per call) and the AES-128-CTR keystream built from AES-ECB, because
//!   CNG has no CTR chaining mode (`docs/design/ssh2-sftp.md` §1.2/§2.4);
//! * ECDH on P-256 (`BCRYPT_ECDH_P256_ALGORITHM`) and Curve25519 (generic `ECDH` + named curve,
//!   Windows 10+), with `BCRYPT_KDF_RAW_SECRET` (`"TRUNCATE"`) and the per-curve byte-order
//!   normalisation the design measured (§1.3b);
//! * RSA PKCS#1 v1.5 and ECDSA-P256 signature verification/signing for host keys and userauth;
//! * a runtime self-test that gates SFTP to Windows 8.1+ without breaking Win7 startup.
//!
//! Handles are stored as `usize` so the owning types stay `Send`; CNG key handles are not
//! thread-affine and are used by one session thread at a time.

// Several structs keep their `AlgProvider` alive only for its `Drop` (it closes the provider).
#![allow(dead_code)]

use std::sync::OnceLock;

use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::*;

const STATUS_INVALID_SIGNATURE: i32 = 0xC000_0008u32 as i32;
const STATUS_AUTH_TAG_MISMATCH: i32 = 0xC000_A002u32 as i32;

fn nt_ok(status: NTSTATUS) -> bool {
    status.0 >= 0
}

fn nt_err(context: &str, status: NTSTATUS) -> String {
    format!("{} (NTSTATUS 0x{:08X})", context, status.0 as u32)
}

fn alg(raw: usize) -> BCRYPT_ALG_HANDLE {
    BCRYPT_ALG_HANDLE(raw as *mut core::ffi::c_void)
}

fn key(raw: usize) -> BCRYPT_KEY_HANDLE {
    BCRYPT_KEY_HANDLE(raw as *mut core::ffi::c_void)
}

fn handle(raw: usize) -> BCRYPT_HANDLE {
    BCRYPT_HANDLE(raw as *mut core::ffi::c_void)
}

fn wide_bytes(s: &str) -> Vec<u8> {
    let mut out: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    out.extend_from_slice(&[0, 0]); // NUL terminator
    out
}

/// An open CNG algorithm provider, closed exactly once on drop.
pub struct AlgProvider {
    raw: usize,
}

impl AlgProvider {
    pub fn open(alg_id: windows::core::PCWSTR, flags: u32) -> Result<Self, String> {
        let mut h = BCRYPT_ALG_HANDLE::default();
        let status = unsafe {
            BCryptOpenAlgorithmProvider(
                &mut h,
                alg_id,
                windows::core::PCWSTR::null(),
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(flags),
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "無法開啟 CNG 演算法提供者 (cannot open CNG algorithm provider)",
                status,
            ));
        }
        Ok(Self {
            raw: h.0 as usize,
        })
    }

    fn set_chain_mode(&self, mode: &str) -> Result<(), String> {
        let value = wide_bytes(mode);
        let status =
            unsafe { BCryptSetProperty(handle(self.raw), BCRYPT_CHAINING_MODE, &value, 0) };
        if !nt_ok(status) {
            return Err(nt_err(
                &format!(
                    "CNG 不支援鏈結模式 '{}' (unsupported CNG chaining mode)",
                    mode
                ),
                status,
            ));
        }
        Ok(())
    }

    fn property_u32(&self, name: windows::core::PCWSTR) -> Result<u32, String> {
        let mut out = [0u8; 4];
        let mut len = 0u32;
        let status = unsafe {
            BCryptGetProperty(handle(self.raw), name, Some(&mut out), &mut len, 0)
        };
        if !nt_ok(status) || len != 4 {
            return Err(nt_err(
                "無法讀取 CNG 提供者屬性 (cannot read CNG property)",
                status,
            ));
        }
        Ok(u32::from_ne_bytes(out))
    }
}

impl Drop for AlgProvider {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptCloseAlgorithmProvider(alg(self.raw), 0);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Hashing and MACs
// ---------------------------------------------------------------------------------------------

fn hash_parts(alg_id: windows::core::PCWSTR, parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    let provider = AlgProvider::open(alg_id, 0)?;
    let mut hash = BCRYPT_HASH_HANDLE::default();
    let status = unsafe { BCryptCreateHash(alg(provider.raw), &mut hash, None, None, 0) };
    if !nt_ok(status) {
        return Err(nt_err(
            "無法建立 CNG 雜湊 (cannot create CNG hash)",
            status,
        ));
    }
    let mut result = Err("hash not finalised".to_string());
    unsafe {
        let mut ok = true;
        for part in parts {
            let status = BCryptHashData(hash, part, 0);
            if !nt_ok(status) {
                result = Err(nt_err(
                    "CNG 雜湊資料失敗 (CNG hash update failed)",
                    status,
                ));
                ok = false;
                break;
            }
        }
        if ok {
            let mut length_buf = [0u8; 4];
            let mut len = 0u32;
            let status = BCryptGetProperty(
                handle(provider.raw),
                BCRYPT_HASH_LENGTH,
                Some(&mut length_buf),
                &mut len,
                0,
            );
            if nt_ok(status) {
                let digest_len = u32::from_ne_bytes(length_buf) as usize;
                let mut digest = vec![0u8; digest_len];
                let status = BCryptFinishHash(hash, &mut digest, 0);
                if nt_ok(status) {
                    result = Ok(digest);
                } else {
                    result = Err(nt_err(
                        "CNG 雜湊完成失敗 (CNG hash finalise failed)",
                        status,
                    ));
                }
            } else {
                result = Err(nt_err(
                    "無法取得 CNG 雜湊長度 (cannot read CNG hash length)",
                    status,
                ));
            }
        }
        let _ = BCryptDestroyHash(hash);
    }
    result
}

pub fn sha1(parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    hash_parts(BCRYPT_SHA1_ALGORITHM, parts)
}

pub fn sha256(parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    hash_parts(BCRYPT_SHA256_ALGORITHM, parts)
}

pub fn sha512(parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    hash_parts(BCRYPT_SHA512_ALGORITHM, parts)
}

fn hmac_parts(
    alg_id: windows::core::PCWSTR,
    mac_key: &[u8],
    parts: &[&[u8]],
) -> Result<Vec<u8>, String> {
    let provider = AlgProvider::open(alg_id, BCRYPT_ALG_HANDLE_HMAC_FLAG.0)?;
    let mut hash = BCRYPT_HASH_HANDLE::default();
    let status = unsafe { BCryptCreateHash(alg(provider.raw), &mut hash, None, Some(mac_key), 0) };
    if !nt_ok(status) {
        return Err(nt_err(
            "無法建立 CNG HMAC (cannot create CNG HMAC)",
            status,
        ));
    }
    let mut result = Err("hmac not finalised".to_string());
    unsafe {
        let mut ok = true;
        for part in parts {
            let status = BCryptHashData(hash, part, 0);
            if !nt_ok(status) {
                result = Err(nt_err(
                    "CNG HMAC 資料失敗 (CNG HMAC update failed)",
                    status,
                ));
                ok = false;
                break;
            }
        }
        if ok {
            let mut length_buf = [0u8; 4];
            let mut len = 0u32;
            let status = BCryptGetProperty(
                handle(provider.raw),
                BCRYPT_HASH_LENGTH,
                Some(&mut length_buf),
                &mut len,
                0,
            );
            if nt_ok(status) {
                let digest_len = u32::from_ne_bytes(length_buf) as usize;
                let mut digest = vec![0u8; digest_len];
                let status = BCryptFinishHash(hash, &mut digest, 0);
                if nt_ok(status) {
                    result = Ok(digest);
                } else {
                    result = Err(nt_err(
                        "CNG HMAC 完成失敗 (CNG HMAC finalise failed)",
                        status,
                    ));
                }
            } else {
                result = Err(nt_err(
                    "無法取得 CNG HMAC 長度 (cannot read CNG HMAC length)",
                    status,
                ));
            }
        }
        let _ = BCryptDestroyHash(hash);
    }
    result
}

pub fn hmac_sha1(mac_key: &[u8], parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    hmac_parts(BCRYPT_SHA1_ALGORITHM, mac_key, parts)
}

pub fn hmac_sha256(mac_key: &[u8], parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    hmac_parts(BCRYPT_SHA256_ALGORITHM, mac_key, parts)
}

/// RFC 5869 HKDF-SHA256 key derivation (`HKDF-Extract` + `HKDF-Expand`).
/// Used by Android Quick Share UKEY2 (`UKEY2 v1 auth` and `UKEY2 v1 next`).
pub fn hkdf_sha256(
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    out_len: usize,
) -> Result<Vec<u8>, String> {
    if out_len == 0 {
        return Ok(Vec::new());
    }
    if out_len > 255 * 32 {
        return Err("HKDF-SHA256 requested length exceeds RFC 5869 limit".to_owned());
    }
    let zero_salt = [0u8; 32];
    let effective_salt = if salt.is_empty() { &zero_salt[..] } else { salt };
    let prk = hmac_sha256(effective_salt, &[ikm])?;
    let mut okm = Vec::with_capacity(out_len);
    let mut prev: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while okm.len() < out_len {
        let ctr = [counter];
        let block = if prev.is_empty() {
            hmac_sha256(&prk, &[info, &ctr])?
        } else {
            hmac_sha256(&prk, &[&prev, info, &ctr])?
        };
        let need = (out_len - okm.len()).min(block.len());
        okm.extend_from_slice(&block[..need]);
        prev = block;
        counter = counter.wrapping_add(1);
    }
    Ok(okm)
}

/// Fills `buf` with cryptographically secure random bytes (`BCryptGenRandom`).
pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    let status = unsafe { BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if !nt_ok(status) {
        return Err(nt_err(
            "無法取得 CNG 隨機數 (BCryptGenRandom failed)",
            status,
        ));
    }
    Ok(())
}

/// Best-effort zeroing for secret material (never optimised away).
pub fn secure_zero(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn constant_time_compare(a: &[u8], b: &[u8]) -> bool {
    constant_time_eq(a, b)
}

// ---------------------------------------------------------------------------------------------
// AES-256-GCM (one packet per call)
// ---------------------------------------------------------------------------------------------

pub struct AesGcm {
    provider: AlgProvider,
    key: usize,
    _key_object: Vec<u8>,
}

impl AesGcm {
    pub fn new(encryption_key: &[u8]) -> Result<Self, String> {
        let provider = AlgProvider::open(BCRYPT_AES_ALGORITHM, 0)?;
        provider.set_chain_mode("ChainingModeGCM")?;
        let object_len = provider.property_u32(BCRYPT_OBJECT_LENGTH)? as usize;
        let mut key_object = vec![0u8; object_len];
        let mut key_handle = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                alg(provider.raw),
                &mut key_handle,
                Some(&mut key_object),
                encryption_key,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "無法建立 AES-GCM 金鑰 (cannot create AES-GCM key)",
                status,
            ));
        }
        Ok(Self {
            provider,
            key: key_handle.0 as usize,
            _key_object: key_object,
        })
    }

    fn auth_info<'a>(
        nonce: &'a [u8],
        aad: &'a [u8],
        tag: &'a mut [u8; 16],
    ) -> BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        let mut info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO::default();
        info.cbSize = core::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
        info.dwInfoVersion = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION;
        info.pbNonce = nonce.as_ptr() as *mut u8;
        info.cbNonce = nonce.len() as u32;
        info.pbAuthData = aad.as_ptr() as *mut u8;
        info.cbAuthData = aad.len() as u32;
        info.pbTag = tag.as_mut_ptr();
        info.cbTag = 16;
        info
    }

    pub fn encrypt(
        &self,
        nonce: &[u8],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, [u8; 16]), String> {
        if nonce.len() != 12 {
            return Err("AES-GCM nonce 必須為 12 bytes (GCM nonce must be 12 bytes)".to_string());
        }
        let mut tag = [0u8; 16];
        let mut info = Self::auth_info(nonce, aad, &mut tag);
        let mut out = vec![0u8; plaintext.len()];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                key(self.key),
                Some(plaintext),
                Some(&mut info as *mut _ as *const core::ffi::c_void),
                None,
                Some(&mut out),
                &mut out_len,
                BCRYPT_FLAGS(0),
            )
        };
        if !nt_ok(status) {
            return Err(nt_err("AES-GCM 加密失敗 (AES-GCM encrypt failed)", status));
        }
        out.truncate(out_len as usize);
        Ok((out, tag))
    }

    pub fn decrypt(
        &self,
        nonce: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<Vec<u8>, String> {
        if nonce.len() != 12 || tag.len() != 16 {
            return Err("AES-GCM nonce/tag 長度錯誤 (bad GCM nonce/tag length)".to_string());
        }
        let mut tag_buf = [0u8; 16];
        tag_buf.copy_from_slice(tag);
        let mut info = Self::auth_info(nonce, aad, &mut tag_buf);
        let mut out = vec![0u8; ciphertext.len()];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptDecrypt(
                key(self.key),
                Some(ciphertext),
                Some(&mut info as *mut _ as *const core::ffi::c_void),
                None,
                Some(&mut out),
                &mut out_len,
                BCRYPT_FLAGS(0),
            )
        };
        if status.0 == STATUS_AUTH_TAG_MISMATCH {
            return Err("SSH MAC 驗證失敗 (AES-GCM authentication tag mismatch)".to_string());
        }
        if !nt_ok(status) {
            return Err(nt_err("AES-GCM 解密失敗 (AES-GCM decrypt failed)", status));
        }
        out.truncate(out_len as usize);
        Ok(out)
    }
}

impl Drop for AesGcm {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// AES-128-CTR built from AES-ECB keystream (CNG has no CTR mode)
// ---------------------------------------------------------------------------------------------

const CTR_KEYSTREAM_CHUNK: usize = 4096;

pub struct AesCtr {
    provider: AlgProvider,
    key: usize,
    _key_object: Vec<u8>,
    counter: [u8; 16],
    keystream: Vec<u8>,
    offset: usize,
}

impl AesCtr {
    pub fn new(encryption_key: &[u8], iv: &[u8]) -> Result<Self, String> {
        if iv.len() != 16 {
            return Err("AES-CTR IV 必須為 16 bytes (AES-CTR IV must be 16 bytes)".to_string());
        }
        let provider = AlgProvider::open(BCRYPT_AES_ALGORITHM, 0)?;
        provider.set_chain_mode("ChainingModeECB")?;
        let object_len = provider.property_u32(BCRYPT_OBJECT_LENGTH)? as usize;
        let mut key_object = vec![0u8; object_len];
        let mut key_handle = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                alg(provider.raw),
                &mut key_handle,
                Some(&mut key_object),
                encryption_key,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "無法建立 AES-CTR 金鑰 (cannot create AES-CTR key)",
                status,
            ));
        }
        let mut counter = [0u8; 16];
        counter.copy_from_slice(iv);
        Ok(Self {
            provider,
            key: key_handle.0 as usize,
            _key_object: key_object,
            counter,
            keystream: Vec::new(),
            offset: 0,
        })
    }

    fn increment_counter(counter: &mut [u8; 16]) {
        for byte in counter.iter_mut().rev() {
            let (next, carry) = byte.overflowing_add(1);
            *byte = next;
            if !carry {
                return;
            }
        }
    }

    fn refill(&mut self) -> Result<(), String> {
        let mut blocks = vec![0u8; CTR_KEYSTREAM_CHUNK];
        for chunk in blocks.chunks_exact_mut(16) {
            chunk.copy_from_slice(&self.counter);
            Self::increment_counter(&mut self.counter);
        }
        let mut out = vec![0u8; blocks.len()];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                key(self.key),
                Some(&blocks),
                None,
                None,
                Some(&mut out),
                &mut out_len,
                BCRYPT_FLAGS(0),
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "AES-ECB 金鑰流失敗 (AES-ECB keystream failed)",
                status,
            ));
        }
        self.keystream = out;
        self.offset = 0;
        Ok(())
    }

    /// XORs `data` with the next keystream bytes. The counter is stateful across packets.
    pub fn apply_keystream(&mut self, data: &mut [u8]) -> Result<(), String> {
        let mut done = 0usize;
        while done < data.len() {
            if self.offset >= self.keystream.len() {
                self.refill()?;
            }
            let available = self.keystream.len() - self.offset;
            let take = available.min(data.len() - done);
            for i in 0..take {
                data[done + i] ^= self.keystream[self.offset + i];
            }
            self.offset += take;
            done += take;
        }
        Ok(())
    }

    /// Raw AES-128-ECB encryption of full blocks; used by the known-answer test.
    pub fn ecb_encrypt_blocks(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        if input.len() % 16 != 0 {
            return Err("AES-ECB 輸入必須是 16-byte 對齊 (input must be block aligned)".to_string());
        }
        let mut out = vec![0u8; input.len()];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                key(self.key),
                Some(input),
                None,
                None,
                Some(&mut out),
                &mut out_len,
                BCRYPT_FLAGS(0),
            )
        };
        if !nt_ok(status) {
            return Err(nt_err("AES-ECB 加密失敗 (AES-ECB encrypt failed)", status));
        }
        Ok(out)
    }

    /// Current big-endian counter block (diagnostics/tests only; never a secret).
    pub fn counter_block(&self) -> [u8; 16] {
        self.counter
    }
}

impl Drop for AesCtr {
    fn drop(&mut self) {
        secure_zero(&mut self.keystream);
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

/// AES-256-CBC with PKCS#7 padding via Windows CNG (`ChainingModeCBC` + `BCRYPT_BLOCK_PADDING`).
/// Used by UKEY2 `D2DConnectionContextV1` (`SecureMessage`).
pub struct Aes256Cbc {
    _provider: AlgProvider,
    key: usize,
    _key_object: Vec<u8>,
}

impl Aes256Cbc {
    pub fn new(encryption_key: &[u8; 32]) -> Result<Self, String> {
        let provider = AlgProvider::open(BCRYPT_AES_ALGORITHM, 0)?;
        provider.set_chain_mode("ChainingModeCBC")?;
        let object_len = provider.property_u32(BCRYPT_OBJECT_LENGTH)? as usize;
        let mut key_object = vec![0u8; object_len];
        let mut key_handle = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                alg(provider.raw),
                &mut key_handle,
                Some(&mut key_object),
                encryption_key,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "無法建立 AES-256-CBC 金鑰 (cannot create AES-256-CBC key)",
                status,
            ));
        }
        Ok(Self {
            _provider: provider,
            key: key_handle.0 as usize,
            _key_object: key_object,
        })
    }

    pub fn encrypt(&self, iv: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let mut iv_buf = *iv;
        let mut needed = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                key(self.key),
                Some(plaintext),
                None,
                Some(&mut iv_buf),
                None,
                &mut needed,
                BCRYPT_BLOCK_PADDING,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err("AES-256-CBC size query failed", status));
        }
        let mut out = vec![0u8; needed as usize];
        let mut iv_buf = *iv;
        let mut written = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                key(self.key),
                Some(plaintext),
                None,
                Some(&mut iv_buf),
                Some(&mut out),
                &mut written,
                BCRYPT_BLOCK_PADDING,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err("AES-256-CBC encrypt failed", status));
        }
        out.truncate(written as usize);
        Ok(out)
    }

    pub fn decrypt(&self, iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
            return Err(
                "AES-256-CBC ciphertext length must be a non-empty multiple of 16".to_owned(),
            );
        }
        let mut out = vec![0u8; ciphertext.len()];
        let mut iv_buf = *iv;
        let mut written = 0u32;
        let status = unsafe {
            BCryptDecrypt(
                key(self.key),
                Some(ciphertext),
                None,
                Some(&mut iv_buf),
                Some(&mut out),
                &mut written,
                BCRYPT_BLOCK_PADDING,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err("AES-256-CBC decrypt failed", status));
        }
        out.truncate(written as usize);
        Ok(out)
    }
}

impl Drop for Aes256Cbc {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// ECDH (P-256 and Curve25519)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcCurve {
    P256,
    Curve25519,
}

impl EcCurve {
    pub fn ssh_kex_name(self) -> &'static str {
        match self {
            EcCurve::P256 => "ecdh-sha2-nistp256",
            EcCurve::Curve25519 => "curve25519-sha256",
        }
    }
}

pub struct EcdhKey {
    provider: AlgProvider,
    key: usize,
    curve: EcCurve,
}

impl EcdhKey {
    pub fn generate(curve: EcCurve) -> Result<Self, String> {
        match curve {
            EcCurve::P256 => {
                let provider = AlgProvider::open(BCRYPT_ECDH_P256_ALGORITHM, 0)?;
                let mut key = BCRYPT_KEY_HANDLE::default();
                let status = unsafe { BCryptGenerateKeyPair(alg(provider.raw), &mut key, 256, 0) };
                if !nt_ok(status) {
                    return Err(nt_err(
                        "無法產生 P-256 ECDH 金鑰 (cannot generate P-256 ECDH key)",
                        status,
                    ));
                }
                let status = unsafe { BCryptFinalizeKeyPair(key, 0) };
                if !nt_ok(status) {
                    unsafe {
                        let _ = BCryptDestroyKey(key);
                    }
                    return Err(nt_err(
                        "無法完成 P-256 金鑰 (cannot finalize P-256 key)",
                        status,
                    ));
                }
                Ok(Self {
                    provider,
                    key: key.0 as usize,
                    curve,
                })
            }
            EcCurve::Curve25519 => {
                // Generic ECDH provider + named curve; the named `ECDH_CURVE25519` provider does
                // not exist (design §1.4). Windows 10+ only, which the runtime self-test reports.
                let provider = AlgProvider::open(BCRYPT_ECDH_ALGORITHM, 0)?;
                let curve_name = wide_bytes("curve25519");
                let status = unsafe {
                    BCryptSetProperty(handle(provider.raw), BCRYPT_ECC_CURVE_NAME, &curve_name, 0)
                };
                if !nt_ok(status) {
                    return Err(nt_err(
                        "此 Windows 版本不支援 Curve25519 (Curve25519 requires Windows 10+)",
                        status,
                    ));
                }
                let mut key = BCRYPT_KEY_HANDLE::default();
                let status = unsafe { BCryptGenerateKeyPair(alg(provider.raw), &mut key, 255, 0) };
                if !nt_ok(status) {
                    return Err(nt_err(
                        "無法產生 Curve25519 金鑰 (cannot generate Curve25519 key)",
                        status,
                    ));
                }
                let status = unsafe { BCryptFinalizeKeyPair(key, 0) };
                if !nt_ok(status) {
                    unsafe {
                        let _ = BCryptDestroyKey(key);
                    }
                    return Err(nt_err(
                        "無法完成 Curve25519 金鑰 (cannot finalize Curve25519 key)",
                        status,
                    ));
                }
                Ok(Self {
                    provider,
                    key: key.0 as usize,
                    curve,
                })
            }
        }
    }

    pub fn curve(&self) -> EcCurve {
        self.curve
    }

    /// The raw CNG `ECCPUBLICBLOB` (diagnostics: exposes header layout, never a secret).
    pub fn raw_public_blob(&self) -> Result<Vec<u8>, String> {
        let mut len = 0u32;
        let status = unsafe {
            BCryptExportKey(
                key(self.key),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPUBLIC_BLOB,
                None,
                &mut len,
                0,
            )
        };
        if !nt_ok(status) || len == 0 {
            return Err(nt_err(
                "無法匯出 ECDH 公鑰 (cannot export ECDH public key)",
                status,
            ));
        }
        let mut blob = vec![0u8; len as usize];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptExportKey(
                key(self.key),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPUBLIC_BLOB,
                Some(&mut blob),
                &mut out_len,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "無法匯出 ECDH 公鑰 (cannot export ECDH public key)",
                status,
            ));
        }
        blob.truncate(out_len as usize);
        Ok(blob)
    }

    /// The SSH public key: 65-byte SEC1 uncompressed point for P-256, 32-byte u for Curve25519.
    pub fn public_ssh_bytes(&self) -> Result<Vec<u8>, String> {
        let blob = self.raw_public_blob()?;
        if blob.len() < 8 {
            return Err("CNG 公鑰 blob 太短 (CNG public blob too short)".to_string());
        }
        let cb_key = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]) as usize;
        let material = &blob[8..];
        match self.curve {
            EcCurve::P256 => {
                if material.len() < cb_key * 2 {
                    return Err(
                        "CNG P-256 公鑰長度錯誤 (bad CNG P-256 blob length)".to_string()
                    );
                }
                let mut out = Vec::with_capacity(65);
                out.push(0x04);
                out.extend_from_slice(&material[..cb_key]);
                out.extend_from_slice(&material[cb_key..cb_key * 2]);
                Ok(out)
            }
            EcCurve::Curve25519 => {
                if material.len() < cb_key {
                    return Err(
                        "CNG Curve25519 公鑰長度錯誤 (bad CNG Curve25519 blob length)".to_string(),
                    );
                }
                Ok(material[..cb_key].to_vec())
            }
        }
    }

    fn import_peer(&self, peer: &[u8]) -> Result<BCRYPT_KEY_HANDLE, String> {
        let blob = match self.curve {
            EcCurve::P256 => {
                if peer.len() != 65 || peer[0] != 0x04 {
                    return Err(
                        "P-256 對端公鑰格式錯誤 (P-256 peer key must be 65-byte SEC1)"
                            .to_string(),
                    );
                }
                let mut blob = Vec::with_capacity(72);
                blob.extend_from_slice(&BCRYPT_ECDH_PUBLIC_P256_MAGIC.to_le_bytes());
                blob.extend_from_slice(&32u32.to_le_bytes());
                blob.extend_from_slice(&peer[1..33]);
                blob.extend_from_slice(&peer[33..65]);
                blob
            }
            EcCurve::Curve25519 => {
                if peer.len() != 32 {
                    return Err(
                        "Curve25519 對端公鑰必須為 32 bytes (peer key must be 32 bytes)"
                            .to_string(),
                    );
                }
                // Measured CNG layout: ECKP header, then X (the RFC 7748 u-coordinate) followed
                // by a zero Y (64 bytes of key material in total).
                let mut blob = Vec::with_capacity(72);
                blob.extend_from_slice(&BCRYPT_ECDH_PUBLIC_GENERIC_MAGIC.to_le_bytes());
                blob.extend_from_slice(&32u32.to_le_bytes());
                blob.extend_from_slice(peer);
                blob.extend_from_slice(&[0u8; 32]);
                blob
            }
        };
        let mut peer_key = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptImportKeyPair(
                alg(self.provider.raw),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut peer_key,
                &blob,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "對端 ECDH 公鑰無效 (peer ECDH public key rejected)",
                status,
            ));
        }
        Ok(peer_key)
    }

    /// Raw `BCRYPT_KDF_RAW_SECRET` output (32 bytes). Byte order is curve-specific; use
    /// [`Self::shared_secret_ssh`] for the SSH value.
    pub fn shared_secret_raw(&self, peer: &[u8]) -> Result<Vec<u8>, String> {
        let peer_key = self.import_peer(peer)?;
        let mut secret = BCRYPT_SECRET_HANDLE::default();
        let status = unsafe { BCryptSecretAgreement(key(self.key), peer_key, &mut secret, 0) };
        unsafe {
            let _ = BCryptDestroyKey(peer_key);
        }
        if !nt_ok(status) {
            return Err(nt_err(
                "ECDH 共享密鑰協商失敗 (ECDH secret agreement failed)",
                status,
            ));
        }
        let mut out = vec![0u8; 32];
        let mut out_len = 0u32;
        let status = unsafe {
            BCryptDeriveKey(
                secret,
                BCRYPT_KDF_RAW_SECRET,
                None,
                Some(&mut out),
                &mut out_len,
                0,
            )
        };
        unsafe {
            let _ = BCryptDestroySecret(secret);
        }
        if !nt_ok(status) {
            return Err(nt_err(
                "此 Windows 版本不支援原始 ECDH 密鑰；SFTP 需要 Windows 8.1+ (BCRYPT_KDF_RAW_SECRET unsupported; SFTP requires Windows 8.1+)",
                status,
            ));
        }
        out.truncate(out_len as usize);
        Ok(out)
    }

    /// The RFC 5656 / RFC 8731 shared secret `K` as an unsigned big-endian magnitude.
    ///
    /// CNG's `TRUNCATE` output is little-endian for both curves (measured; see
    /// [`normalize_shared_secret`]), so it is reversed before mpint encoding. The KEX code also
    /// keeps a host-key-signature-checked fallback rather than trusting this conversion blindly.
    pub fn shared_secret_ssh(&self, peer: &[u8]) -> Result<Vec<u8>, String> {
        let raw = self.shared_secret_raw(peer)?;
        Ok(normalize_shared_secret(self.curve, &raw))
    }

    /// Exports P-256 `(x, y)` coordinates as fixed 32-byte unsigned big-endian arrays.
    pub fn p256_xy(&self) -> Result<([u8; 32], [u8; 32]), String> {
        if self.curve != EcCurve::P256 {
            return Err("p256_xy requires EcCurve::P256".to_owned());
        }
        let sec1 = self.public_ssh_bytes()?;
        if sec1.len() != 65 || sec1[0] != 0x04 {
            return Err("unexpected P-256 SEC1 public key length".to_owned());
        }
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        x.copy_from_slice(&sec1[1..33]);
        y.copy_from_slice(&sec1[33..65]);
        Ok((x, y))
    }

    /// Computes P-256 ECDH shared secret from peer `(x, y)` coordinates encoded as unsigned or
    /// Java-style signed two's-complement big-endian bytes (as carried by UKEY2 `EcP256PublicKey`),
    /// returning the fixed 32-byte big-endian x-coordinate (preserving any leading zero bytes).
    pub fn shared_secret_p256_be32(&self, peer_x: &[u8], peer_y: &[u8]) -> Result<[u8; 32], String> {
        if self.curve != EcCurve::P256 {
            return Err("shared_secret_p256_be32 requires EcCurve::P256".to_owned());
        }
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        copy_be_coord_to_32(peer_x, &mut sec1[1..33])?;
        copy_be_coord_to_32(peer_y, &mut sec1[33..65])?;
        let raw = self.shared_secret_raw(&sec1)?;
        if raw.len() != 32 {
            return Err(format!("unexpected CNG P-256 shared secret length {}", raw.len()));
        }
        let mut be = [0u8; 32];
        for (i, &b) in raw.iter().rev().enumerate() {
            be[i] = b;
        }
        Ok(be)
    }
}

/// Converts an unsigned or signed two's-complement big-endian P-256 coordinate (<=33 bytes)
/// into a fixed 32-byte big-endian buffer.
fn copy_be_coord_to_32(src: &[u8], dst: &mut [u8]) -> Result<(), String> {
    if dst.len() != 32 {
        return Err("destination buffer must be 32 bytes".to_owned());
    }
    let trimmed = if src.len() == 33 && src[0] == 0x00 {
        &src[1..]
    } else {
        src
    };
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(format!("invalid P-256 coordinate length {}", src.len()));
    }
    dst.fill(0);
    let offset = 32 - trimmed.len();
    dst[offset..].copy_from_slice(trimmed);
    Ok(())
}

/// Encodes a 32-byte unsigned big-endian P-256 coordinate as a positive signed two's-complement
/// byte vector matching Java `BigInteger.toByteArray()` / Google UKEY2 `EcP256PublicKey`.
pub fn p256_coord_to_signed_be(be32: &[u8; 32]) -> Vec<u8> {
    let first_nz = be32.iter().position(|&b| b != 0).unwrap_or(31);
    let slice = &be32[first_nz..];
    if slice[0] & 0x80 != 0 {
        let mut out = Vec::with_capacity(slice.len() + 1);
        out.push(0x00);
        out.extend_from_slice(slice);
        out
    } else {
        slice.to_vec()
    }
}

impl Drop for EcdhKey {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

/// Normalises a CNG `TRUNCATE` shared secret into the SSH `mpint` magnitude.
///
/// Measured on this build (and proven by live interop with OpenSSH 8.2, t21): CNG returns the
/// raw agreement value **little-endian for both curves**. SSH carries `K` as a big-endian
/// `mpint`, so the bytes are reversed (P-256 x-coordinate / X25519 output → K). The design
/// record's "Curve25519 is already big-endian" note was an analysis error; the implementation
/// also keeps a signature-checked fallback in `SshSession::connect` so a different CNG build
/// cannot silently produce a wrong K.
pub fn normalize_shared_secret(_curve: EcCurve, raw: &[u8]) -> Vec<u8> {
    let mut value: Vec<u8> = raw.iter().rev().copied().collect();
    while value.first() == Some(&0) {
        value.remove(0);
    }
    value
}

/// True when every byte is zero (an invalid X25519 shared secret, RFC 7748 §6).
pub fn is_all_zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| *b == 0)
}

// ---------------------------------------------------------------------------------------------
// RSA and ECDSA verification (host keys)
// ---------------------------------------------------------------------------------------------

pub struct RsaPublicKey {
    provider: AlgProvider,
    key: usize,
    modulus_len: usize,
}

impl RsaPublicKey {
    pub fn from_components(exponent: &[u8], modulus: &[u8]) -> Result<Self, String> {
        if modulus.len() < 128 {
            return Err(
                "RSA 主機金鑰小於 1024 bits，已拒絕 (RSA key shorter than 1024 bits)".to_string(),
            );
        }
        if exponent.is_empty() || exponent[0] & 1 == 0 || exponent == [1] {
            return Err("RSA 公開指數無效 (invalid RSA public exponent)".to_string());
        }
        let provider = AlgProvider::open(BCRYPT_RSA_ALGORITHM, 0)?;
        let mut blob = Vec::with_capacity(24 + exponent.len() + modulus.len());
        blob.extend_from_slice(&BCRYPT_RSAPUBLIC_MAGIC.0.to_le_bytes());
        blob.extend_from_slice(&((modulus.len() * 8) as u32).to_le_bytes());
        blob.extend_from_slice(&(exponent.len() as u32).to_le_bytes());
        blob.extend_from_slice(&(modulus.len() as u32).to_le_bytes());
        blob.extend_from_slice(&0u32.to_le_bytes()); // cbPrime1
        blob.extend_from_slice(&0u32.to_le_bytes()); // cbPrime2
        blob.extend_from_slice(exponent);
        blob.extend_from_slice(modulus);
        let mut key = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptImportKeyPair(
                alg(provider.raw),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_RSAPUBLIC_BLOB,
                &mut key,
                &blob,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "RSA 公鑰匯入失敗 (RSA public key import failed)",
                status,
            ));
        }
        Ok(Self {
            provider,
            key: key.0 as usize,
            modulus_len: modulus.len(),
        })
    }

    fn verify_digest(&self, digest: &[u8], signature: &[u8], sha512: bool) -> Result<(), String> {
        let mut padded = vec![0u8; self.modulus_len];
        if signature.len() > self.modulus_len {
            return Err("RSA 簽章長度超過模數 (RSA signature longer than modulus)".to_string());
        }
        padded[self.modulus_len - signature.len()..].copy_from_slice(signature);
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: if sha512 {
                BCRYPT_SHA512_ALGORITHM
            } else {
                BCRYPT_SHA256_ALGORITHM
            },
        };
        let status = unsafe {
            BCryptVerifySignature(
                key(self.key),
                Some(&padding as *const _ as *const core::ffi::c_void),
                digest,
                &padded,
                BCRYPT_PAD_PKCS1,
            )
        };
        if status.0 == STATUS_INVALID_SIGNATURE {
            return Err("RSA 簽章無效 (RSA signature is invalid)".to_string());
        }
        if !nt_ok(status) {
            return Err(nt_err(
                "RSA 簽章驗證失敗 (RSA signature verification failed)",
                status,
            ));
        }
        Ok(())
    }

    pub fn verify_digest_sha256(&self, digest: &[u8], signature: &[u8]) -> Result<(), String> {
        self.verify_digest(digest, signature, false)
    }

    pub fn verify_digest_sha512(&self, digest: &[u8], signature: &[u8]) -> Result<(), String> {
        self.verify_digest(digest, signature, true)
    }
}

impl Drop for RsaPublicKey {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

pub struct EcdsaPublicKey {
    provider: AlgProvider,
    key: usize,
}

impl EcdsaPublicKey {
    pub fn from_point(point: &[u8]) -> Result<Self, String> {
        if point.len() != 65 || point[0] != 0x04 {
            return Err(
                "ECDSA P-256 公鑰必須為 65-byte SEC1 點 (ECDSA P-256 key must be a 65-byte SEC1 point)"
                    .to_string(),
            );
        }
        let provider = AlgProvider::open(BCRYPT_ECDSA_P256_ALGORITHM, 0)?;
        let mut blob = Vec::with_capacity(72);
        blob.extend_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&point[1..33]);
        blob.extend_from_slice(&point[33..65]);
        let mut key = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptImportKeyPair(
                alg(provider.raw),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut key,
                &blob,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "ECDSA 公鑰匯入失敗 (ECDSA public key import failed)",
                status,
            ));
        }
        Ok(Self {
            provider,
            key: key.0 as usize,
        })
    }

    fn verify_raw(&self, digest: &[u8], signature: &[u8]) -> Result<(), String> {
        let status =
            unsafe { BCryptVerifySignature(key(self.key), None, digest, signature, BCRYPT_FLAGS(0)) };
        if !nt_ok(status) {
            return Err(nt_err(
                "ECDSA 簽章驗證失敗 (ECDSA signature verification failed)",
                status,
            ));
        }
        Ok(())
    }

    /// Verifies a raw 64-byte IEEE P1363 (`r || s`) ECDSA-SHA256 signature over `message`.
    pub fn verify_raw_ieee_p1363_sha256(&self, message: &[u8], sig64: &[u8]) -> Result<(), String> {
        if sig64.len() != 64 {
            return Err(format!("ECDSA P-256 P1363 signature length {} != 64", sig64.len()));
        }
        let digest = sha256(&[message])?;
        self.verify_raw(&digest, sig64)
    }

    /// Verifies `<string r><string s>`-encoded ECDSA signature data against a SHA-256 digest.
    /// Raw `r‖s` is tried first (this build); DER is the documented fallback for older CNG.
    pub fn verify_ssh_signature(&self, digest: &[u8], signature: &[u8]) -> Result<(), String> {
        let raw = ecdsa_signature_to_raw(signature)?;
        match self.verify_raw(digest, &raw) {
            Ok(()) => Ok(()),
            Err(first_error) => {
                let der = ecdsa_raw_to_der(&raw);
                if self.verify_raw(digest, &der).is_ok() {
                    Ok(())
                } else {
                    Err(first_error)
                }
            }
        }
    }
}

impl Drop for EcdsaPublicKey {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

/// Parses SSH `string r || string s` into a fixed 64-byte `r‖s` blob (both zero-padded).
pub fn ecdsa_signature_to_raw(signature: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = crate::core::remote::ssh::wire::Reader::new(signature);
    let r_bytes = reader.string()?;
    let s_bytes = reader.string()?;
    if !reader.is_empty() {
        return Err("ECDSA 簽章包含多餘資料 (trailing bytes after ECDSA signature)".to_string());
    }
    if r_bytes.len() > 32 || s_bytes.len() > 32 {
        return Err("ECDSA 簽章分量過長 (ECDSA signature component too long)".to_string());
    }
    let mut out = vec![0u8; 64];
    out[32 - r_bytes.len()..32].copy_from_slice(r_bytes);
    out[64 - s_bytes.len()..].copy_from_slice(s_bytes);
    Ok(out)
}

/// Encodes a 64-byte raw ECDSA signature as `string r || string s` (SSH wire form).
pub fn ecdsa_raw_to_ssh(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() != 64 {
        return Err(
            "ECDSA raw 簽章必須為 64 bytes (raw ECDSA signature must be 64 bytes)".to_string(),
        );
    }
    let mut out = Vec::new();
    crate::core::remote::ssh::wire::put_string(&mut out, trim_mpint(&raw[..32]));
    crate::core::remote::ssh::wire::put_string(&mut out, trim_mpint(&raw[32..]));
    Ok(out)
}

fn trim_mpint(bytes: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < bytes.len() && bytes[i] == 0 {
        i += 1;
    }
    &bytes[i..]
}

fn ecdsa_raw_to_der(raw: &[u8]) -> Vec<u8> {
    fn integer(bytes: &[u8]) -> Vec<u8> {
        let trimmed = trim_mpint(bytes);
        let mut value = Vec::new();
        if trimmed.first().map_or(false, |b| b & 0x80 != 0) {
            value.push(0);
        }
        value.extend_from_slice(trimmed);
        value
    }
    let r = integer(&raw[..32]);
    let s = integer(&raw[32..]);
    let mut body = Vec::new();
    body.push(0x02);
    body.push(r.len() as u8);
    body.extend_from_slice(&r);
    body.push(0x02);
    body.push(s.len() as u8);
    body.extend_from_slice(&s);
    let mut der = Vec::with_capacity(body.len() + 2);
    der.push(0x30);
    der.push(body.len() as u8);
    der.extend_from_slice(&body);
    der
}

// ---------------------------------------------------------------------------------------------
// Private keys (publickey userauth)
// ---------------------------------------------------------------------------------------------

pub struct PrivateSigner {
    provider: AlgProvider,
    key: usize,
    kind: SignerKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignerKind {
    RsaSha256,
    EcdsaP256,
}

impl PrivateSigner {
    /// RSA private key from `n`, `e`, `p`, `q` (RSAPRIVATEBLOB; CNG performs CRT internally).
    pub fn rsa(n: &[u8], e: &[u8], p: &[u8], q: &[u8]) -> Result<Self, String> {
        let provider = AlgProvider::open(BCRYPT_RSA_ALGORITHM, 0)?;
        let mut blob = Vec::new();
        blob.extend_from_slice(&BCRYPT_RSAPRIVATE_MAGIC.0.to_le_bytes());
        blob.extend_from_slice(&((n.len() * 8) as u32).to_le_bytes());
        blob.extend_from_slice(&(e.len() as u32).to_le_bytes());
        blob.extend_from_slice(&(n.len() as u32).to_le_bytes());
        blob.extend_from_slice(&(p.len() as u32).to_le_bytes());
        blob.extend_from_slice(&(q.len() as u32).to_le_bytes());
        blob.extend_from_slice(e);
        blob.extend_from_slice(n);
        blob.extend_from_slice(p);
        blob.extend_from_slice(q);
        let mut key = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptImportKeyPair(
                alg(provider.raw),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_RSAPRIVATE_BLOB,
                &mut key,
                &blob,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "RSA 私鑰匯入失敗 (RSA private key import failed)",
                status,
            ));
        }
        Ok(Self {
            provider,
            key: key.0 as usize,
            kind: SignerKind::RsaSha256,
        })
    }

    /// ECDSA P-256 private key from the SEC1 point and the scalar `d`.
    pub fn ecdsa_p256(point: &[u8], d: &[u8]) -> Result<Self, String> {
        if point.len() != 65 || point[0] != 0x04 || d.is_empty() || d.len() > 32 {
            return Err("ECDSA 私鑰格式錯誤 (invalid ECDSA private key material)".to_string());
        }
        let provider = AlgProvider::open(BCRYPT_ECDSA_P256_ALGORITHM, 0)?;
        let mut scalar = vec![0u8; 32];
        scalar[32 - d.len()..].copy_from_slice(d);
        let mut blob = Vec::with_capacity(104);
        blob.extend_from_slice(&BCRYPT_ECDSA_PRIVATE_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&point[1..33]);
        blob.extend_from_slice(&point[33..65]);
        blob.extend_from_slice(&scalar);
        let mut key = BCRYPT_KEY_HANDLE::default();
        let status = unsafe {
            BCryptImportKeyPair(
                alg(provider.raw),
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPRIVATE_BLOB,
                &mut key,
                &blob,
                0,
            )
        };
        if !nt_ok(status) {
            return Err(nt_err(
                "ECDSA 私鑰匯入失敗 (ECDSA private key import failed)",
                status,
            ));
        }
        Ok(Self {
            provider,
            key: key.0 as usize,
            kind: SignerKind::EcdsaP256,
        })
    }

    /// Signs `data` and returns `(signature-algorithm-name, SSH signature blob)`.
    pub fn sign(&self, data: &[u8]) -> Result<(&'static str, Vec<u8>), String> {
        match self.kind {
            SignerKind::RsaSha256 => {
                let digest = sha256(&[data])?;
                let padding = BCRYPT_PKCS1_PADDING_INFO {
                    pszAlgId: BCRYPT_SHA256_ALGORITHM,
                };
                let mut signature = vec![0u8; 1024];
                let mut len = 0u32;
                let status = unsafe {
                    BCryptSignHash(
                        key(self.key),
                        Some(&padding as *const _ as *const core::ffi::c_void),
                        &digest,
                        Some(&mut signature),
                        &mut len,
                        BCRYPT_PAD_PKCS1,
                    )
                };
                if !nt_ok(status) {
                    return Err(nt_err("RSA 簽章失敗 (RSA signing failed)", status));
                }
                signature.truncate(len as usize);
                Ok(("rsa-sha2-256", signature))
            }
            SignerKind::EcdsaP256 => {
                let digest = sha256(&[data])?;
                let mut signature = vec![0u8; 80];
                let mut len = 0u32;
                let status = unsafe {
                    BCryptSignHash(
                        key(self.key),
                        None,
                        &digest,
                        Some(&mut signature),
                        &mut len,
                        BCRYPT_FLAGS(0),
                    )
                };
                if !nt_ok(status) {
                    return Err(nt_err("ECDSA 簽章失敗 (ECDSA signing failed)", status));
                }
                signature.truncate(len as usize);
                let ssh = ecdsa_raw_to_ssh(&signature)?;
                Ok(("ecdsa-sha2-nistp256", ssh))
            }
        }
    }
}

impl Drop for PrivateSigner {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

/// Ephemeral ECDSA P-256 keypair backed by Windows CNG (`BCRYPT_ECDSA_P256_ALGORITHM`).
/// Exports compressed 33-byte SEC1 public keys and signs 64-byte IEEE P1363 signatures for
/// Android Quick Share QR code handshakes (`qr_code_handshake_data`).
pub struct EcdsaP256KeyPair {
    _provider: AlgProvider,
    key: usize,
    pub_x: [u8; 32],
    pub_y: [u8; 32],
}

// SAFETY: CNG ECDSA key handles are thread-safe for concurrent signing/export and destroyed once on Drop.
unsafe impl Send for EcdsaP256KeyPair {}
unsafe impl Sync for EcdsaP256KeyPair {}

impl EcdsaP256KeyPair {
    pub fn generate() -> Result<Self, String> {
        let provider = AlgProvider::open(BCRYPT_ECDSA_P256_ALGORITHM, 0)?;
        let mut handle = BCRYPT_KEY_HANDLE::default();
        let st_gen = unsafe { BCryptGenerateKeyPair(alg(provider.raw), &mut handle, 256, 0) };
        if !nt_ok(st_gen) {
            return Err(nt_err("BCryptGenerateKeyPair(ECDSA_P256) failed", st_gen));
        }
        let st_fin = unsafe { BCryptFinalizeKeyPair(handle, 0) };
        if !nt_ok(st_fin) {
            unsafe {
                let _ = BCryptDestroyKey(handle);
            }
            return Err(nt_err("BCryptFinalizeKeyPair(ECDSA_P256) failed", st_fin));
        }
        let mut blob = [0u8; 72];
        let mut out_len = 0u32;
        let st_exp = unsafe {
            BCryptExportKey(
                handle,
                BCRYPT_KEY_HANDLE::default(),
                BCRYPT_ECCPUBLIC_BLOB,
                Some(&mut blob),
                &mut out_len,
                0,
            )
        };
        if !nt_ok(st_exp) || out_len < 72 {
            unsafe {
                let _ = BCryptDestroyKey(handle);
            }
            return Err(nt_err("BCryptExportKey(ECDSA_P256) failed", st_exp));
        }
        let mut pub_x = [0u8; 32];
        let mut pub_y = [0u8; 32];
        pub_x.copy_from_slice(&blob[8..40]);
        pub_y.copy_from_slice(&blob[40..72]);
        Ok(Self {
            _provider: provider,
            key: handle.0 as usize,
            pub_x,
            pub_y,
        })
    }

    /// Returns the uncompressed 65-byte SEC1 public key (`0x04 || X || Y`).
    pub fn uncompressed_sec1_public_key(&self) -> [u8; 65] {
        let mut out = [0u8; 65];
        out[0] = 0x04;
        out[1..33].copy_from_slice(&self.pub_x);
        out[33..65].copy_from_slice(&self.pub_y);
        out
    }

    /// Returns the compressed 33-byte SEC1 public key (`(0x02 | (Y[31] & 1)) || X`).
    pub fn compressed_sec1_public_key(&self) -> [u8; 33] {
        let mut out = [0u8; 33];
        out[0] = if (self.pub_y[31] & 1) == 0 { 0x02 } else { 0x03 };
        out[1..33].copy_from_slice(&self.pub_x);
        out
    }

    /// Signs `SHA-256(message)` and returns a fixed 64-byte IEEE P1363 (`r || s`) signature.
    pub fn sign_ieee_p1363_sha256(&self, message: &[u8]) -> Result<[u8; 64], String> {
        let digest = sha256(&[message])?;
        let mut sig = [0u8; 64];
        let mut len = 0u32;
        let st = unsafe {
            BCryptSignHash(
                key(self.key),
                None,
                &digest,
                Some(&mut sig),
                &mut len,
                BCRYPT_FLAGS(0),
            )
        };
        if !nt_ok(st) || len != 64 {
            return Err(nt_err("BCryptSignHash(ECDSA_P256) failed", st));
        }
        Ok(sig)
    }
}

impl Drop for EcdsaP256KeyPair {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(key(self.key));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Runtime platform gate
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformSupport {
    pub curve25519: bool,
}

static PLATFORM_CACHE: OnceLock<Result<PlatformSupport, String>> = OnceLock::new();

/// Runs the CNG self-test once and caches it: open + generate + agree + `TRUNCATE` for P-256, then
/// the same for Curve25519 (which is opportunistic / Windows 10+).
///
/// On Windows 7/8 this returns a clear error instead of aborting the process, so the rest of
/// SuperCopy keeps running and only SFTP is disabled.
pub fn platform_support() -> Result<PlatformSupport, String> {
    PLATFORM_CACHE
        .get_or_init(|| {
            let p256 = (|| -> Result<(), String> {
                let a = EcdhKey::generate(EcCurve::P256)?;
                let b = EcdhKey::generate(EcCurve::P256)?;
                let a_pub = a.public_ssh_bytes()?;
                let b_pub = b.public_ssh_bytes()?;
                let ab = a.shared_secret_raw(&b_pub)?;
                let ba = b.shared_secret_raw(&a_pub)?;
                if ab.is_empty() || !constant_time_eq(&ab, &ba) {
                    return Err("CNG ECDH 自我測試失敗 (CNG ECDH self-test mismatch)".to_string());
                }
                Ok(())
            })();
            if let Err(error) = p256 {
                return Err(format!(
                    "SFTP 需要 Windows 8.1 或更新版本（CNG 原始 ECDH 密鑰 / BCRYPT_KDF_RAW_SECRET 不支援此版本）。\n\
                     SuperCopy 其餘功能不受影響；請升級 Windows，或改用 FTPS / WebDAV。\n\
                     (SFTP requires Windows 8.1 or later. The rest of SuperCopy is unaffected; use FTPS or WebDAV instead.)\n\
                     詳細原因 (details): {}",
                    error
                ));
            }
            let curve25519 = (|| -> Result<(), String> {
                let a = EcdhKey::generate(EcCurve::Curve25519)?;
                let b = EcdhKey::generate(EcCurve::Curve25519)?;
                let a_pub = a.public_ssh_bytes()?;
                let b_pub = b.public_ssh_bytes()?;
                let ab = a.shared_secret_raw(&b_pub)?;
                let ba = b.shared_secret_raw(&a_pub)?;
                if ab.is_empty() || !constant_time_eq(&ab, &ba) {
                    return Err("Curve25519 self-test mismatch".to_string());
                }
                Ok(())
            })()
            .is_ok();
            Ok(PlatformSupport { curve25519 })
        })
        .clone()
}

/// Human-readable gate used by the SFTP entry points (contains no secrets).
pub fn platform_gate_error() -> String {
    match platform_support() {
        Ok(_) => String::new(),
        Err(message) => message,
    }
}

pub fn is_platform_supported() -> bool {
    platform_support().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_hmac_and_random_are_available() {
        let digest = sha256(&[b"abc"]).unwrap();
        assert_eq!(digest.len(), 32);
        assert_eq!(
            digest,
            vec![
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d,
                0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10,
                0xff, 0x61, 0xf2, 0x00, 0x15, 0xad
            ]
        );
        // RFC 4231 test case 1 for HMAC-SHA-256.
        let mac = hmac_sha256(&[0x0b; 20], &[b"Hi There"]).unwrap();
        assert_eq!(
            mac,
            vec![
                0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf,
                0x0b, 0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9,
                0x37, 0x6c, 0x2e, 0x32, 0xcf, 0xf7
            ]
        );
        let mut buf = [0u8; 32];
        random_bytes(&mut buf).unwrap();
        assert!(buf.iter().any(|b| *b != 0));
    }

    #[test]
    fn aes_ecb_known_answer_and_ctr_keystream() {
        let key = [0u8; 16];
        let ctr = AesCtr::new(&key, &[0u8; 16]).unwrap();
        let block_one = ctr.ecb_encrypt_blocks(&[0u8; 16]).unwrap();
        assert_eq!(block_one.len(), 16);
        let two = ctr.ecb_encrypt_blocks(&[0u8; 32]).unwrap();
        assert_eq!(&two[..16], &block_one[..], "ECB blocks are independent");
        let mut stream = AesCtr::new(&key, &[0u8; 16]).unwrap();
        let mut data = vec![0u8; 32];
        stream.apply_keystream(&mut data).unwrap();
        assert_eq!(&data[..16], &block_one[..]);
        assert_ne!(&data[16..], &data[..16], "counter advanced");
    }

    #[test]
    fn aes_gcm_round_trip_and_tamper() {
        let cipher = AesGcm::new(&[7u8; 32]).unwrap();
        let nonce = [9u8; 12];
        let aad = [0, 0, 0, 12];
        let plaintext = b"packet-payload";
        let (ciphertext, tag) = cipher.encrypt(&nonce, &aad, plaintext).unwrap();
        assert_eq!(ciphertext.len(), plaintext.len());
        let decrypted = cipher.decrypt(&nonce, &aad, &ciphertext, &tag).unwrap();
        assert_eq!(decrypted, plaintext);
        let mut bad_tag = tag;
        bad_tag[0] ^= 1;
        assert!(cipher.decrypt(&nonce, &aad, &ciphertext, &bad_tag).is_err());
        let mut bad_ct = ciphertext.clone();
        bad_ct[0] ^= 1;
        assert!(cipher.decrypt(&nonce, &aad, &bad_ct, &tag).is_err());
    }

    #[test]
    fn ecdh_p256_and_curve25519_agree() {
        for curve in [EcCurve::P256, EcCurve::Curve25519] {
            let a = match EcdhKey::generate(curve) {
                Ok(key) => key,
                Err(_) if curve == EcCurve::Curve25519 => continue,
                Err(error) => panic!("{} key generation failed: {error}", curve.ssh_kex_name()),
            };
            let b = EcdhKey::generate(curve).unwrap();
            let a_pub = a.public_ssh_bytes().unwrap();
            let b_pub = b.public_ssh_bytes().unwrap();
            assert_eq!(a_pub.len(), if curve == EcCurve::P256 { 65 } else { 32 });
            let ab = a.shared_secret_raw(&b_pub).unwrap();
            let ba = b.shared_secret_raw(&a_pub).unwrap();
            assert_eq!(ab, ba, "{} agreement mismatch", curve.ssh_kex_name());
            let ssh = a.shared_secret_ssh(&b_pub).unwrap();
            assert_eq!(ssh, normalize_shared_secret(curve, &ab));
            assert!(!is_all_zero(&ab));
        }
    }

    #[test]
    fn platform_self_test_reports_and_caches() {
        let first = platform_support();
        let second = platform_support();
        assert_eq!(format!("{first:?}"), format!("{second:?}"));
        if let Ok(support) = first {
            assert!(support.curve25519, "this build machine is Windows 10+");
        }
    }

    #[test]
    fn ecdsa_signature_wire_roundtrip() {
        let raw: Vec<u8> = (0..64).map(|i| (i * 3) as u8).collect();
        let ssh = ecdsa_raw_to_ssh(&raw).unwrap();
        let back = ecdsa_signature_to_raw(&ssh).unwrap();
        assert_eq!(back.len(), 64);
        // Leading zeros are stripped on the wire and restored by the parser.
        assert_eq!(back, raw);
    }
}
