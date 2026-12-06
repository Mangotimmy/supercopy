//! Zero-dependency SHA-256 and HMAC-SHA256 implementations.
//!
//! The portable Rust implementation conforms to FIPS 180-4 and RFC 2104; file hashing can also
//! use the shared Windows CNG provider.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
};

/// Shared Windows CNG SHA-256 provider. The provider is process-lifetime state; each hasher owns
/// and destroys its independent hash handle.
static SHA256_PROVIDER: OnceLock<Result<usize, String>> = OnceLock::new();

fn sha256_provider() -> Result<BCRYPT_ALG_HANDLE, String> {
    let provider = SHA256_PROVIDER.get_or_init(|| unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let status = BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_SHA256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        );
        if status.0 < 0 {
            Err(format!(
                "BCryptOpenAlgorithmProvider(SHA256) failed: 0x{:08X}",
                status.0 as u32
            ))
        } else {
            Ok(alg.0 as usize)
        }
    });

    provider
        .as_ref()
        .map(|raw| BCRYPT_ALG_HANDLE(*raw as *mut c_void))
        .map_err(Clone::clone)
}

/// Streaming Windows CNG SHA-256 hasher. Its algorithm provider is shared and cached process-wide.
pub struct CngSha256 {
    hash: BCRYPT_HASH_HANDLE,
}

impl CngSha256 {
    /// Creates a per-hasher CNG state using the shared SHA-256 provider.
    pub fn new() -> Result<Self, String> {
        let alg = sha256_provider()?;
        unsafe {
            let mut hash = BCRYPT_HASH_HANDLE::default();
            let status = BCryptCreateHash(alg, &mut hash, None, None, 0);
            if status.0 < 0 {
                return Err(format!(
                    "BCryptCreateHash(SHA256) failed: 0x{:08X}",
                    status.0 as u32
                ));
            }
            Ok(Self { hash })
        }
    }

    /// Feeds data in ULONG-sized chunks so oversized slices are never truncated by the Win32 API.
    pub fn update(&mut self, data: &[u8]) -> Result<(), String> {
        for chunk in data.chunks(u32::MAX as usize) {
            if chunk.is_empty() {
                continue;
            }
            let status = unsafe { BCryptHashData(self.hash, chunk, 0) };
            if status.0 < 0 {
                return Err(format!("BCryptHashData failed: 0x{:08X}", status.0 as u32));
            }
        }
        Ok(())
    }

    /// Finalizes the hash and returns the raw 32-byte digest.
    pub fn finalize(self) -> Result<[u8; 32], String> {
        let mut digest = [0u8; 32];
        let status = unsafe { BCryptFinishHash(self.hash, &mut digest, 0) };
        if status.0 < 0 {
            return Err(format!(
                "BCryptFinishHash failed: 0x{:08X}",
                status.0 as u32
            ));
        }
        Ok(digest)
    }

    /// Computes the SHA-256 digest of a slice in one shot.
    pub fn digest_bytes(data: &[u8]) -> Result<[u8; 32], String> {
        let mut hasher = Self::new()?;
        hasher.update(data)?;
        hasher.finalize()
    }
}

impl Drop for CngSha256 {
    fn drop(&mut self) {
        unsafe {
            if !self.hash.is_invalid() {
                let _ = BCryptDestroyHash(self.hash);
                self.hash = BCRYPT_HASH_HANDLE::default();
            }
        }
    }
}

/// Computes SHA-256 hash of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// Computes HMAC-SHA256 of `message` using `key`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let kh = sha256(key);
        k[..32].copy_from_slice(&kh);
    } else {
        k[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5C;
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

/// Computes a 16-bit CRC checksum (CCITT polynomial 0x1021).
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

// ---------------------------------------------------------------------------------------------
// Pure-Rust SHA-256 Engine
// ---------------------------------------------------------------------------------------------

pub struct Sha256 {
    state: [u32; 8],
    count: u64,
    buffer: [u8; 64],
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            count: 0,
            buffer: [0u8; 64],
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        let buf_idx = (self.count & 63) as usize;
        self.count += data.len() as u64;

        if buf_idx > 0 {
            let space = 64 - buf_idx;
            if data.len() >= space {
                self.buffer[buf_idx..64].copy_from_slice(&data[..space]);
                self.process_block(&self.buffer.clone());
                data = &data[space..];
            } else {
                self.buffer[buf_idx..buf_idx + data.len()].copy_from_slice(data);
                return;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.process_block(&block);
            data = &data[64..];
        }

        if !data.len() == 0 || !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.count * 8;
        let buf_idx = (self.count & 63) as usize;

        let mut pad = [0u8; 128];
        pad[0] = 0x80;
        let pad_len = if buf_idx < 56 {
            56 - buf_idx
        } else {
            120 - buf_idx
        };

        for i in 0..8 {
            pad[pad_len + i] = ((bit_len >> ((7 - i) * 8)) & 0xFF) as u8;
        }

        self.update(&pad[..pad_len + 8]);

        let mut out = [0u8; 32];
        for (i, val) in self.state.iter().enumerate() {
            out[i * 4] = ((val >> 24) & 0xFF) as u8;
            out[i * 4 + 1] = ((val >> 16) & 0xFF) as u8;
            out[i * 4 + 2] = ((val >> 8) & 0xFF) as u8;
            out[i * 4 + 3] = (val & 0xFF) as u8;
        }
        out
    }

    fn process_block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = ((block[i * 4] as u32) << 24)
                | ((block[i * 4 + 1] as u32) << 16)
                | ((block[i * 4 + 2] as u32) << 8)
                | (block[i * 4 + 3] as u32);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha256_empty() {
        let h = sha256(b"");
        let hex = h.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        assert_eq!(hex, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn test_sha256_hello() {
        let h = sha256(b"hello");
        let hex = h.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        assert_eq!(hex, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
    }

    #[test]
    fn cng_sha256_matches_pure_rust_at_boundaries_and_across_chunks() {
        for size in [
            0,
            1,
            63,
            64,
            65,
            1024 * 1024 - 1,
            1024 * 1024,
            1024 * 1024 + 97,
        ] {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let expected = sha256(&data);
            let mut cng = CngSha256::new().expect("CNG SHA-256 provider");
            for chunk in data.chunks(64 * 1024) {
                cng.update(chunk).expect("CNG SHA-256 update");
            }
            assert_eq!(
                cng.finalize().expect("CNG SHA-256 finalize"),
                expected,
                "size={size}"
            );
        }
    }

    #[test]
    fn test_hmac_sha256() {
        let h = hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog");
        let hex = h.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        assert_eq!(hex, "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8");
    }
}
