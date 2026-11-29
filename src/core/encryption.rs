//! Destination file encryption using Windows CNG AES-256-GCM + PBKDF2-HMAC-SHA256 (Feature #11).
//!
//! File format (`SCENC1`, chunked streaming authenticated encryption):
//! - Magic: `b"SCENC1"` (6 bytes)
//! - PBKDF2 iterations: `u32` LE (4 bytes)
//! - Salt: 16 random bytes
//! - Base nonce prefix: 8 random bytes (each chunk uses `prefix || chunk_index_u32_le` = 12 bytes)
//! - Repeated chunks until EOF:
//!   - `plain_len: u32` LE (4 bytes)
//!   - `ciphertext: [u8; plain_len]`
//!   - `auth_tag: [u8; 16]` (authenticated with chunk index as AAD so chunks cannot be reordered)
//!
//! Zero external crates; reuses the audited CNG wrapper in `crate::core::remote::ssh::cng`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use crate::core::path_utils::to_extended_path;
use crate::core::remote::ssh::cng::{hmac_sha256, random_bytes, secure_zero, AesGcm};

const MAGIC: &[u8; 6] = b"SCENC1";
const CHUNK_SIZE: usize = 64 * 1024;
/// Default PBKDF2-HMAC-SHA256 iteration count (balanced for interactive desktop & test speed).
pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 100_000;

/// Derives a 32-byte AES-256 key from `passphrase` and `salt` via RFC 2898 PBKDF2-HMAC-SHA256.
pub fn derive_key_pbkdf2(passphrase: &str, salt: &[u8], iterations: u32) -> Result<[u8; 32], String> {
    let iters = iterations.max(1);
    let pw = passphrase.as_bytes();
    let block_num = 1u32.to_be_bytes();
    let mut u = hmac_sha256(pw, &[salt, &block_num])?;
    if u.len() != 32 {
        return Err("unexpected HMAC-SHA256 output length".to_string());
    }
    let mut result = [0u8; 32];
    result.copy_from_slice(&u);
    for _ in 1..iters {
        u = hmac_sha256(pw, &[&u])?;
        for (dst, src) in result.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    secure_zero(&mut u);
    Ok(result)
}

fn chunk_nonce(prefix: &[u8; 8], chunk_index: u32) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..8].copy_from_slice(prefix);
    nonce[8..12].copy_from_slice(&chunk_index.to_le_bytes());
    nonce
}

/// Encrypts `source_path` into `dest_path` using AES-256-GCM with a key derived from `passphrase`.
pub fn encrypt_file(
    source_path: &Path,
    dest_path: &Path,
    passphrase: &str,
    iterations: u32,
) -> Result<u64, String> {
    if passphrase.is_empty() {
        return Err("encryption passphrase cannot be empty".to_string());
    }
    let src_ext = to_extended_path(&source_path.to_string_lossy());
    let mut src = File::open(&src_ext)
        .map_err(|e| format!("open plaintext {}: {e}", source_path.display()))?;

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let dst_ext = to_extended_path(&dest_path.to_string_lossy());
    let mut dst = File::create(&dst_ext)
        .map_err(|e| format!("create encrypted {}: {e}", dest_path.display()))?;

    let mut salt = [0u8; 16];
    let mut nonce_prefix = [0u8; 8];
    random_bytes(&mut salt)?;
    random_bytes(&mut nonce_prefix)?;

    let mut key = derive_key_pbkdf2(passphrase, &salt, iterations)?;
    let cipher = AesGcm::new(&key)?;
    secure_zero(&mut key);

    let mut header = Vec::with_capacity(6 + 4 + 16 + 8);
    header.extend_from_slice(MAGIC);
    header.extend_from_slice(&iterations.max(1).to_le_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce_prefix);
    dst.write_all(&header)
        .map_err(|e| format!("write header: {e}"))?;

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut chunk_idx = 0u32;
    let mut total_plain = 0u64;
    loop {
        let n = src
            .read(&mut buf)
            .map_err(|e| format!("read plaintext: {e}"))?;
        if n == 0 && chunk_idx > 0 {
            break;
        }
        let nonce = chunk_nonce(&nonce_prefix, chunk_idx);
        let aad = chunk_idx.to_le_bytes();
        let (ct, tag) = cipher.encrypt(&nonce, &aad, &buf[..n])?;
        dst.write_all(&(n as u32).to_le_bytes())
            .map_err(|e| format!("write chunk len: {e}"))?;
        dst.write_all(&ct)
            .map_err(|e| format!("write ciphertext: {e}"))?;
        dst.write_all(&tag)
            .map_err(|e| format!("write auth tag: {e}"))?;
        total_plain += n as u64;
        chunk_idx = chunk_idx.wrapping_add(1);
        if n == 0 {
            // Empty file encoded as one 0-byte authenticated chunk.
            break;
        }
    }
    dst.flush().map_err(|e| format!("flush encrypted: {e}"))?;
    Ok(total_plain)
}

/// Decrypts an `SCENC1` file at `source_path` into `dest_path`, authenticating every chunk.
/// On authentication failure (wrong passphrase or tampering), deletes the partial output file.
pub fn decrypt_file(
    source_path: &Path,
    dest_path: &Path,
    passphrase: &str,
) -> Result<u64, String> {
    let src_ext = to_extended_path(&source_path.to_string_lossy());
    let mut src = File::open(&src_ext)
        .map_err(|e| format!("open encrypted {}: {e}", source_path.display()))?;

    let mut header = [0u8; 34];
    src.read_exact(&mut header)
        .map_err(|e| format!("read encrypted header: {e}"))?;
    if &header[0..6] != MAGIC {
        return Err("invalid encrypted file magic (expected SCENC1)".to_string());
    }
    let iterations = u32::from_le_bytes([header[6], header[7], header[8], header[9]]);
    let salt = &header[10..26];
    let mut nonce_prefix = [0u8; 8];
    nonce_prefix.copy_from_slice(&header[26..34]);

    let mut key = derive_key_pbkdf2(passphrase, salt, iterations)?;
    let cipher = AesGcm::new(&key)?;
    secure_zero(&mut key);

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let dst_ext = to_extended_path(&dest_path.to_string_lossy());
    let mut dst = File::create(&dst_ext)
        .map_err(|e| format!("create decrypted {}: {e}", dest_path.display()))?;

    let mut chunk_idx = 0u32;
    let mut total_plain = 0u64;
    let mut len_buf = [0u8; 4];
    loop {
        match src.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && chunk_idx > 0 => break,
            Err(e) => {
                drop(dst);
                let _ = fs::remove_file(&dst_ext);
                return Err(format!("read chunk length: {e}"));
            }
        }
        let plain_len = u32::from_le_bytes(len_buf) as usize;
        if plain_len > 16 * 1024 * 1024 {
            drop(dst);
            let _ = fs::remove_file(&dst_ext);
            return Err("corrupt chunk length in encrypted file".to_string());
        }
        let mut ct = vec![0u8; plain_len];
        let mut tag = [0u8; 16];
        if let Err(e) = src.read_exact(&mut ct).and_then(|_| src.read_exact(&mut tag)) {
            drop(dst);
            let _ = fs::remove_file(&dst_ext);
            return Err(format!("truncated encrypted chunk: {e}"));
        }
        let nonce = chunk_nonce(&nonce_prefix, chunk_idx);
        let aad = chunk_idx.to_le_bytes();
        let plain = match cipher.decrypt(&nonce, &aad, &ct, &tag) {
            Ok(p) => p,
            Err(e) => {
                drop(dst);
                let _ = fs::remove_file(&dst_ext);
                return Err(format!("authentication failed at chunk {chunk_idx}: {e}"));
            }
        };
        if let Err(e) = dst.write_all(&plain) {
            drop(dst);
            let _ = fs::remove_file(&dst_ext);
            return Err(format!("write plaintext: {e}"));
        }
        total_plain += plain.len() as u64;
        chunk_idx = chunk_idx.wrapping_add(1);
    }
    dst.flush().map_err(|e| format!("flush plaintext: {e}"))?;
    Ok(total_plain)
}
