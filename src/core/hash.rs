//! Zero-dependency streaming hash algorithms used by verification.
//!
//! Supported (settings `hash_algo`): xxHash64, MD5, SHA-1, SHA-256, SHA-512, SHA3-256, SHA3-512.
//! Algorithm state is implemented in pure Rust; file-oriented SHA-256 uses Windows CNG when
//! available and falls back to the portable implementation.

use std::sync::OnceLock;

use crate::core::crypto_hash::{CngSha256, Sha256};

/// Hash algorithm selected for verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HashAlgo {
    #[default]
    Xxh64,
    Blake3,
    Md5,
    Sha1,
    Sha256,
    Sha512,
    Sha3_256,
    Sha3_512,
}

impl HashAlgo {
    /// Every algorithm in dropdown order.
    pub const ALL: [HashAlgo; 8] = [
        HashAlgo::Xxh64,
        HashAlgo::Blake3,
        HashAlgo::Md5,
        HashAlgo::Sha1,
        HashAlgo::Sha256,
        HashAlgo::Sha512,
        HashAlgo::Sha3_256,
        HashAlgo::Sha3_512,
    ];

    /// Stable settings key.
    pub fn key(self) -> &'static str {
        match self {
            Self::Xxh64 => "xxh64",
            Self::Blake3 => "blake3",
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
            Self::Sha3_256 => "sha3-256",
            Self::Sha3_512 => "sha3-512",
        }
    }

    /// Human readable label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Xxh64 => "xxHash64 (64bit)",
            Self::Blake3 => "BLAKE3 (256bit · 高速)",
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
            Self::Sha512 => "SHA-512",
            Self::Sha3_256 => "SHA3-256",
            Self::Sha3_512 => "SHA3-512",
        }
    }

    /// Parses a settings key; unknown values fall back to the default.
    pub fn parse(text: &str) -> Self {
        let lower = text.trim().to_ascii_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|algo| algo.key() == lower)
            .unwrap_or(match lower.as_str() {
                "blake3" | "b3" => Self::Blake3,
                "sha256" | "sha-256" => Self::Sha256,
                _ => Self::Xxh64,
            })
    }

    /// Index inside [`HashAlgo::ALL`].
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|algo| *algo == self).unwrap_or(0)
    }
}

/// Streaming hasher over any [`HashAlgo`].
pub enum StreamHasher {
    Xxh64(Xxh64),
    Blake3(Blake3),
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
    Sha3(Keccak),
}

impl StreamHasher {
    pub fn new(algo: HashAlgo) -> Self {
        match algo {
            HashAlgo::Xxh64 => Self::Xxh64(Xxh64::new(0)),
            HashAlgo::Blake3 => Self::Blake3(Blake3::new()),
            HashAlgo::Md5 => Self::Md5(Md5::new()),
            HashAlgo::Sha1 => Self::Sha1(Sha1::new()),
            HashAlgo::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgo::Sha512 => Self::Sha512(Sha512::new()),
            HashAlgo::Sha3_256 => Self::Sha3(Keccak::new(136, 32)),
            HashAlgo::Sha3_512 => Self::Sha3(Keccak::new(72, 64)),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Xxh64(h) => h.update(data),
            Self::Blake3(h) => h.update(data),
            Self::Md5(h) => h.update(data),
            Self::Sha1(h) => h.update(data),
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
            Self::Sha3(h) => h.update(data),
        }
    }

    pub fn finish(self) -> Vec<u8> {
        match self {
            Self::Xxh64(h) => h.finish().to_be_bytes().to_vec(),
            Self::Blake3(h) => h.finish().to_vec(),
            Self::Md5(h) => h.finish().to_vec(),
            Self::Sha1(h) => h.finish().to_vec(),
            Self::Sha256(h) => h.finalize().to_vec(),
            Self::Sha512(h) => h.finish().to_vec(),
            Self::Sha3(h) => h.finish(),
        }
    }
}

/// File-oriented hasher that accelerates SHA-256 with CNG and falls back to the portable
/// implementation when the provider cannot be initialized.
pub(crate) enum FileHasher {
    CngSha256(CngSha256),
    Portable(StreamHasher),
}

impl FileHasher {
    pub(crate) fn new(algo: HashAlgo) -> Self {
        if algo == HashAlgo::Sha256 {
            if let Ok(hasher) = CngSha256::new() {
                return Self::CngSha256(hasher);
            }
        }
        Self::Portable(StreamHasher::new(algo))
    }

    pub(crate) fn update(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Self::CngSha256(hasher) => hasher.update(data),
            Self::Portable(hasher) => {
                hasher.update(data);
                Ok(())
            }
        }
    }

    pub(crate) fn finish(self) -> Result<Vec<u8>, String> {
        match self {
            Self::CngSha256(hasher) => hasher.finalize().map(|digest| digest.to_vec()),
            Self::Portable(hasher) => Ok(hasher.finish()),
        }
    }
}

/// One-shot digest helper.
pub fn digest(algo: HashAlgo, data: &[u8]) -> Vec<u8> {
    let mut hasher = StreamHasher::new(algo);
    hasher.update(data);
    hasher.finish()
}

/// Lower-case hexadecimal rendering.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// xxHash64
// ---------------------------------------------------------------------------------------------

const P1: u64 = 11400714785074694791;
const P2: u64 = 14029467366897019727;
const P3: u64 = 1609587929392839161;
const P4: u64 = 9650029242287828579;
const P5: u64 = 2870177450012600261;

pub struct Xxh64 {
    seed: u64,
    v: [u64; 4],
    buf: [u8; 32],
    buf_len: usize,
    total: u64,
}

fn xxh_round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

fn xxh_merge(acc: u64, val: u64) -> u64 {
    (acc ^ xxh_round(0, val)).wrapping_mul(P1).wrapping_add(P4)
}

impl Xxh64 {
    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            v: [
                seed.wrapping_add(P1).wrapping_add(P2),
                seed.wrapping_add(P2),
                seed,
                seed.wrapping_sub(P1),
            ],
            buf: [0; 32],
            buf_len: 0,
            total: 0,
        }
    }

    fn stripe(&mut self, block: &[u8]) {
        for i in 0..4 {
            let lane = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
            self.v[i] = xxh_round(self.v[i], lane);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (32 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 32 {
                let block = self.buf;
                self.stripe(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 32 {
            let (block, rest) = data.split_at(32);
            self.stripe(block);
            data = rest;
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finish(self) -> u64 {
        let mut h = if self.total >= 32 {
            let mut h = self.v[0]
                .rotate_left(1)
                .wrapping_add(self.v[1].rotate_left(7))
                .wrapping_add(self.v[2].rotate_left(12))
                .wrapping_add(self.v[3].rotate_left(18));
            for lane in self.v {
                h = xxh_merge(h, lane);
            }
            h
        } else {
            self.seed.wrapping_add(P5)
        };
        h = h.wrapping_add(self.total);
        let mut rest = &self.buf[..self.buf_len];
        while rest.len() >= 8 {
            let k = xxh_round(0, u64::from_le_bytes(rest[..8].try_into().unwrap()));
            h = (h ^ k).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
            rest = &rest[8..];
        }
        if rest.len() >= 4 {
            let k = u32::from_le_bytes(rest[..4].try_into().unwrap()) as u64;
            h = (h ^ k.wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
            rest = &rest[4..];
        }
        for byte in rest {
            h = (h ^ (*byte as u64).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
        }
        h ^= h >> 33;
        h = h.wrapping_mul(P2);
        h ^= h >> 29;
        h = h.wrapping_mul(P3);
        h ^= h >> 32;
        h
    }
}

// ---------------------------------------------------------------------------------------------
// MD5
// ---------------------------------------------------------------------------------------------

pub struct Md5 {
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

fn md5_k() -> &'static [u32; 64] {
    static K: OnceLock<[u32; 64]> = OnceLock::new();
    K.get_or_init(|| {
        let mut k = [0u32; 64];
        for (i, slot) in k.iter_mut().enumerate() {
            *slot = ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32;
        }
        k
    })
}

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

impl Md5 {
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    fn block(&mut self, block: &[u8; 64]) {
        let k = md5_k();
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(MD5_S[i]));
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        let mut buf = self.buf;
        let mut buf_len = self.buf_len;
        feed_blocks(&mut buf, &mut buf_len, data, |block| self.block(block));
        self.buf = buf;
        self.buf_len = buf_len;
    }

    pub fn finish(mut self) -> [u8; 16] {
        let bit_len = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.total as usize + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bit_len.to_le_bytes());
        let saved_total = self.total;
        self.update(&pad);
        self.total = saved_total;
        let mut out = [0u8; 16];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }
}

/// Shared 64-byte block buffering used by MD5/SHA-1.
fn feed_blocks(
    buf: &mut [u8; 64],
    buf_len: &mut usize,
    mut data: &[u8],
    mut process: impl FnMut(&[u8; 64]),
) {
    if *buf_len > 0 {
        let take = (64 - *buf_len).min(data.len());
        buf[*buf_len..*buf_len + take].copy_from_slice(&data[..take]);
        *buf_len += take;
        data = &data[take..];
        if *buf_len == 64 {
            let block = *buf;
            process(&block);
            *buf_len = 0;
        }
    }
    while data.len() >= 64 {
        let mut block = [0u8; 64];
        block.copy_from_slice(&data[..64]);
        process(&block);
        data = &data[64..];
    }
    if !data.is_empty() {
        buf[..data.len()].copy_from_slice(data);
        *buf_len = data.len();
    }
}

// ---------------------------------------------------------------------------------------------
// SHA-1
// ---------------------------------------------------------------------------------------------

pub struct Sha1 {
    state: [u32; 5],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Sha1 {
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    fn block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A827999u32),
                1 => (b ^ c ^ d, 0x6ED9EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        let mut buf = self.buf;
        let mut buf_len = self.buf_len;
        feed_blocks(&mut buf, &mut buf_len, data, |block| self.block(block));
        self.buf = buf;
        self.buf_len = buf_len;
    }

    pub fn finish(mut self) -> [u8; 20] {
        let bit_len = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.total as usize + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bit_len.to_be_bytes());
        let saved_total = self.total;
        self.update(&pad);
        self.total = saved_total;
        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// SHA-512 (constants derived at first use from the primes, per FIPS 180-4)
// ---------------------------------------------------------------------------------------------

/// 256-bit little-endian limbs.
type U256 = [u64; 4];

fn mul_u256_by_u128(a: &U256, b: u128) -> U256 {
    let b_limbs = [b as u64, (b >> 64) as u64];
    let mut out = [0u64; 4];
    for (j, bl) in b_limbs.iter().enumerate() {
        let mut carry: u128 = 0;
        for i in 0..4 {
            if i + j >= 4 {
                break;
            }
            let cur = out[i + j] as u128 + (a[i] as u128) * (*bl as u128) + carry;
            out[i + j] = cur as u64;
            carry = cur >> 64;
        }
    }
    out
}

fn cmp_u256(a: &U256, b: &U256) -> std::cmp::Ordering {
    for i in (0..4).rev() {
        match a[i].cmp(&b[i]) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// Low 64 bits of `floor(root_n(prime) * 2^64)`, i.e. the fractional part used by SHA-512.
fn fractional_root_bits(prime: u64, degree: u32) -> u64 {
    // target = prime << (64 * degree)
    let mut target: U256 = [0; 4];
    target[degree as usize] = prime;
    let mut x: u128 = 0;
    for bit in (0..70).rev() {
        let candidate = x | (1u128 << bit);
        let mut power: U256 = [candidate as u64, (candidate >> 64) as u64, 0, 0];
        for _ in 1..degree {
            power = mul_u256_by_u128(&power, candidate);
        }
        if cmp_u256(&power, &target) != std::cmp::Ordering::Greater {
            x = candidate;
        }
    }
    x as u64
}

fn sha512_tables() -> &'static ([u64; 80], [u64; 8]) {
    static TABLES: OnceLock<([u64; 80], [u64; 8])> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut primes = Vec::with_capacity(80);
        let mut candidate = 2u64;
        while primes.len() < 80 {
            if primes.iter().all(|p| candidate % p != 0) {
                primes.push(candidate);
            }
            candidate += 1;
        }
        let mut k = [0u64; 80];
        for (i, p) in primes.iter().enumerate() {
            k[i] = fractional_root_bits(*p, 3);
        }
        let mut h = [0u64; 8];
        for (i, p) in primes.iter().take(8).enumerate() {
            h[i] = fractional_root_bits(*p, 2);
        }
        (k, h)
    })
}

pub struct Sha512 {
    state: [u64; 8],
    buf: [u8; 128],
    buf_len: usize,
    total: u128,
}

impl Sha512 {
    pub fn new() -> Self {
        Self { state: sha512_tables().1, buf: [0; 128], buf_len: 0, total: 0 }
    }

    fn block(&mut self, block: &[u8; 128]) {
        let k = &sha512_tables().0;
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = self.state;
        for i in 0..80 {
            let s1 = v[4].rotate_right(14) ^ v[4].rotate_right(18) ^ v[4].rotate_right(41);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(k[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(28) ^ v[0].rotate_right(34) ^ v[0].rotate_right(39);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v[7] = v[6];
            v[6] = v[5];
            v[5] = v[4];
            v[4] = v[3].wrapping_add(t1);
            v[3] = v[2];
            v[2] = v[1];
            v[1] = v[0];
            v[0] = t1.wrapping_add(t2);
        }
        for i in 0..8 {
            self.state[i] = self.state[i].wrapping_add(v[i]);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u128);
        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 128 {
                let block = self.buf;
                self.block(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 128 {
            let mut block = [0u8; 128];
            block.copy_from_slice(&data[..128]);
            self.block(&block);
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 64] {
        let bit_len = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.total as usize + pad.len()) % 128 != 112 {
            pad.push(0);
        }
        pad.extend_from_slice(&bit_len.to_be_bytes());
        let saved_total = self.total;
        self.update(&pad);
        self.total = saved_total;
        let mut out = [0u8; 64];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// SHA-3 (Keccak-f[1600])
// ---------------------------------------------------------------------------------------------

fn keccak_round_constants() -> &'static [u64; 24] {
    static RC: OnceLock<[u64; 24]> = OnceLock::new();
    RC.get_or_init(|| {
        fn lfsr_bit(t: usize) -> bool {
            if t % 255 == 0 {
                return true;
            }
            let mut r: u16 = 1;
            for _ in 1..=(t % 255) {
                r <<= 1;
                if r & 0x100 != 0 {
                    r ^= 0x171;
                }
            }
            r & 1 == 1
        }
        let mut rc = [0u64; 24];
        for (round, slot) in rc.iter_mut().enumerate() {
            for j in 0..=6 {
                if lfsr_bit(j + 7 * round) {
                    *slot |= 1u64 << ((1usize << j) - 1);
                }
            }
        }
        rc
    })
}

fn keccak_rotations() -> &'static [u32; 25] {
    static ROT: OnceLock<[u32; 25]> = OnceLock::new();
    ROT.get_or_init(|| {
        let mut rot = [0u32; 25];
        let (mut x, mut y) = (1usize, 0usize);
        for t in 0..24usize {
            rot[x + 5 * y] = (((t + 1) * (t + 2) / 2) % 64) as u32;
            let next = (y, (2 * x + 3 * y) % 5);
            x = next.0;
            y = next.1;
        }
        rot
    })
}

fn keccak_f(a: &mut [u64; 25]) {
    let rc = keccak_round_constants();
    let rot = keccak_rotations();
    for round in 0..24 {
        // theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        // rho + pi
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let idx = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = a[idx].rotate_left(rot[idx]);
            }
        }
        // chi
        for y in 0..5 {
            for x in 0..5 {
                a[x + 5 * y] = b[x + 5 * y] ^ (!b[(x + 1) % 5 + 5 * y] & b[(x + 2) % 5 + 5 * y]);
            }
        }
        // iota
        a[0] ^= rc[round];
    }
}

pub struct Keccak {
    state: [u64; 25],
    rate: usize,
    out_len: usize,
    buf: Vec<u8>,
}

impl Keccak {
    pub fn new(rate: usize, out_len: usize) -> Self {
        Self { state: [0; 25], rate, out_len, buf: Vec::with_capacity(rate) }
    }

    fn absorb_block(&mut self, block: &[u8]) {
        for (i, chunk) in block.chunks(8).enumerate() {
            let mut lane = [0u8; 8];
            lane[..chunk.len()].copy_from_slice(chunk);
            self.state[i] ^= u64::from_le_bytes(lane);
        }
        keccak_f(&mut self.state);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        if !self.buf.is_empty() {
            let take = (self.rate - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == self.rate {
                let block = std::mem::take(&mut self.buf);
                self.absorb_block(&block);
                self.buf = block;
                self.buf.clear();
            }
        }
        while data.len() >= self.rate {
            let (block, rest) = data.split_at(self.rate);
            self.absorb_block(block);
            data = rest;
        }
        self.buf.extend_from_slice(data);
    }

    pub fn finish(mut self) -> Vec<u8> {
        let message_len = self.buf.len();
        let mut block = std::mem::take(&mut self.buf);
        block.resize(self.rate, 0);
        // Pad10*1 with the SHA-3 domain suffix 0b01 => first pad byte 0x06, last byte |= 0x80.
        block[message_len] ^= 0x06;
        block[self.rate - 1] ^= 0x80;
        self.absorb_block(&block);
        let mut out = Vec::with_capacity(self.out_len);
        for lane in self.state.iter() {
            out.extend_from_slice(&lane.to_le_bytes());
        }
        out.truncate(self.out_len);
        out
    }
}

// ---------------------------------------------------------------------------------------------
// BLAKE3 (pure Rust, zero external dependencies)
// ---------------------------------------------------------------------------------------------

const BLAKE3_OUT_LEN: usize = 32;
const BLAKE3_BLOCK_LEN: usize = 64;
const BLAKE3_CHUNK_LEN: usize = 1024;
const BLAKE3_CHUNK_START: u32 = 1 << 0;
const BLAKE3_CHUNK_END: u32 = 1 << 1;
const BLAKE3_PARENT: u32 = 1 << 2;
const BLAKE3_ROOT: u32 = 1 << 3;

const BLAKE3_IV: [u32; 8] = [
    0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A,
    0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19,
];

const BLAKE3_MSG_PERMUTATION: [usize; 16] = [
    2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8,
];

#[inline]
fn blake3_g(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(mx);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(my);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

#[inline]
fn blake3_round(state: &mut [u32; 16], m: &[u32; 16]) {
    blake3_g(state, 0, 4, 8, 12, m[0], m[1]);
    blake3_g(state, 1, 5, 9, 13, m[2], m[3]);
    blake3_g(state, 2, 6, 10, 14, m[4], m[5]);
    blake3_g(state, 3, 7, 11, 15, m[6], m[7]);
    blake3_g(state, 0, 5, 10, 15, m[8], m[9]);
    blake3_g(state, 1, 6, 11, 12, m[10], m[11]);
    blake3_g(state, 2, 7, 8, 13, m[12], m[13]);
    blake3_g(state, 3, 4, 9, 14, m[14], m[15]);
}

#[inline]
fn blake3_permute(m: &mut [u32; 16]) {
    let mut permuted = [0u32; 16];
    for i in 0..16 {
        permuted[i] = m[BLAKE3_MSG_PERMUTATION[i]];
    }
    *m = permuted;
}

fn blake3_words_from_le_bytes(block: &[u8; BLAKE3_BLOCK_LEN]) -> [u32; 16] {
    let mut words = [0u32; 16];
    for (i, w) in words.iter_mut().enumerate() {
        let off = i * 4;
        *w = u32::from_le_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
    }
    words
}

fn blake3_compress(
    chaining_value: &[u32; 8],
    block_words: &[u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
) -> [u32; 16] {
    let mut state = [
        chaining_value[0],
        chaining_value[1],
        chaining_value[2],
        chaining_value[3],
        chaining_value[4],
        chaining_value[5],
        chaining_value[6],
        chaining_value[7],
        BLAKE3_IV[0],
        BLAKE3_IV[1],
        BLAKE3_IV[2],
        BLAKE3_IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    let mut m = *block_words;
    for r in 0..7 {
        blake3_round(&mut state, &m);
        if r < 6 {
            blake3_permute(&mut m);
        }
    }
    for i in 0..8 {
        state[i] ^= state[i + 8];
        state[i + 8] ^= chaining_value[i];
    }
    state
}

#[derive(Clone, Copy)]
struct Blake3Output {
    input_cv: [u32; 8],
    block_words: [u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
}

impl Blake3Output {
    fn chaining_value(&self) -> [u32; 8] {
        let out = blake3_compress(
            &self.input_cv,
            &self.block_words,
            self.counter,
            self.block_len,
            self.flags,
        );
        [
            out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7],
        ]
    }

    fn root_bytes(&self) -> [u8; BLAKE3_OUT_LEN] {
        let words = blake3_compress(
            &self.input_cv,
            &self.block_words,
            self.counter,
            self.block_len,
            self.flags | BLAKE3_ROOT,
        );
        let mut out = [0u8; BLAKE3_OUT_LEN];
        for (i, word) in words[..8].iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }
}

struct Blake3ChunkState {
    cv: [u32; 8],
    chunk_counter: u64,
    block: [u8; BLAKE3_BLOCK_LEN],
    block_len: u8,
    blocks_compressed: u8,
    flags: u32,
}

impl Blake3ChunkState {
    fn new(key_words: [u32; 8], chunk_counter: u64, flags: u32) -> Self {
        Self {
            cv: key_words,
            chunk_counter,
            block: [0u8; BLAKE3_BLOCK_LEN],
            block_len: 0,
            blocks_compressed: 0,
            flags,
        }
    }

    fn len(&self) -> usize {
        BLAKE3_BLOCK_LEN * usize::from(self.blocks_compressed) + usize::from(self.block_len)
    }

    fn start_flag(&self) -> u32 {
        if self.blocks_compressed == 0 {
            BLAKE3_CHUNK_START
        } else {
            0
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if usize::from(self.block_len) == BLAKE3_BLOCK_LEN {
                let words = blake3_words_from_le_bytes(&self.block);
                let out = blake3_compress(
                    &self.cv,
                    &words,
                    self.chunk_counter,
                    BLAKE3_BLOCK_LEN as u32,
                    self.flags | self.start_flag(),
                );
                self.cv.copy_from_slice(&out[..8]);
                self.blocks_compressed += 1;
                self.block = [0u8; BLAKE3_BLOCK_LEN];
                self.block_len = 0;
            }
            let want = BLAKE3_BLOCK_LEN - usize::from(self.block_len);
            let take = want.min(input.len());
            let start = usize::from(self.block_len);
            self.block[start..start + take].copy_from_slice(&input[..take]);
            self.block_len += take as u8;
            input = &input[take..];
        }
    }

    fn output(&self) -> Blake3Output {
        Blake3Output {
            input_cv: self.cv,
            block_words: blake3_words_from_le_bytes(&self.block),
            counter: self.chunk_counter,
            block_len: u32::from(self.block_len),
            flags: self.flags | self.start_flag() | BLAKE3_CHUNK_END,
        }
    }
}

fn blake3_parent_output(
    left_cv: [u32; 8],
    right_cv: [u32; 8],
    key_words: [u32; 8],
    flags: u32,
) -> Blake3Output {
    let mut block_words = [0u32; 16];
    block_words[..8].copy_from_slice(&left_cv);
    block_words[8..16].copy_from_slice(&right_cv);
    Blake3Output {
        input_cv: key_words,
        block_words,
        counter: 0,
        block_len: BLAKE3_BLOCK_LEN as u32,
        flags: BLAKE3_PARENT | flags,
    }
}

/// Zero-dependency streaming BLAKE3 (256-bit) hasher.
pub struct Blake3 {
    chunk_state: Blake3ChunkState,
    key_words: [u32; 8],
    cv_stack: Vec<[u32; 8]>,
    flags: u32,
}

impl Default for Blake3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Blake3 {
    pub fn new() -> Self {
        Self {
            chunk_state: Blake3ChunkState::new(BLAKE3_IV, 0, 0),
            key_words: BLAKE3_IV,
            cv_stack: Vec::with_capacity(54),
            flags: 0,
        }
    }

    fn add_chunk_cv(&mut self, mut new_cv: [u32; 8], mut total_chunks: u64) {
        while (total_chunks & 1) == 0 {
            if let Some(left_cv) = self.cv_stack.pop() {
                new_cv = blake3_parent_output(left_cv, new_cv, self.key_words, self.flags)
                    .chaining_value();
            }
            total_chunks >>= 1;
        }
        self.cv_stack.push(new_cv);
    }

    pub fn update(&mut self, mut input: &[u8]) {
        // Fast path: when aligned on a 1024-byte chunk boundary and GPU/Hybrid compute is active,
        // dispatch full 1024-byte chunks in parallel on the Direct3D 11 GPU compute shader.
        if self.chunk_state.len() == 0 && input.len() >= 256 * 1024 {
            // Keep at least 1 byte for the final chunk_state so finish() always has a valid tail.
            let max_full_chunks = (input.len() - 1) / BLAKE3_CHUNK_LEN;
            if max_full_chunks > 0 {
                let batch_bytes = max_full_chunks * BLAKE3_CHUNK_LEN;
                let start_counter = self.chunk_state.chunk_counter;
                if let Some(cvs) = crate::platform::gpu_compute::try_blake3_compress_chunks(
                    &input[..batch_bytes],
                    start_counter,
                    self.flags,
                ) {
                    let mut counter = start_counter;
                    for cv in cvs {
                        counter += 1;
                        self.add_chunk_cv(cv, counter);
                    }
                    self.chunk_state =
                        Blake3ChunkState::new(self.key_words, counter, self.flags);
                    input = &input[batch_bytes..];
                }
            }
        }
        while !input.is_empty() {
            if self.chunk_state.len() == BLAKE3_CHUNK_LEN {
                let chunk_cv = self.chunk_state.output().chaining_value();
                let total_chunks = self.chunk_state.chunk_counter + 1;
                self.add_chunk_cv(chunk_cv, total_chunks);
                self.chunk_state = Blake3ChunkState::new(self.key_words, total_chunks, self.flags);
            }
            let want = BLAKE3_CHUNK_LEN - self.chunk_state.len();
            let take = want.min(input.len());
            self.chunk_state.update(&input[..take]);
            input = &input[take..];
        }
    }

    pub fn finish(self) -> [u8; BLAKE3_OUT_LEN] {
        let mut output = self.chunk_state.output();
        let mut idx = self.cv_stack.len();
        while idx > 0 {
            idx -= 1;
            output = blake3_parent_output(
                self.cv_stack[idx],
                output.chaining_value(),
                self.key_words,
                self.flags,
            );
        }
        output.root_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(algo: HashAlgo, data: &[u8]) -> String {
        to_hex(&digest(algo, data))
    }

    #[test]
    fn known_vectors() {
        assert_eq!(hex(HashAlgo::Xxh64, b""), "ef46db3751d8e999");
        assert_eq!(hex(HashAlgo::Xxh64, b"abc"), "44bc2cf5ad770999");
        assert_eq!(
            hex(HashAlgo::Blake3, b""),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_eq!(
            hex(HashAlgo::Blake3, b"abc"),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        assert_eq!(hex(HashAlgo::Md5, b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(HashAlgo::Md5, b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hex(HashAlgo::Sha1, b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(HashAlgo::Sha256, b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(HashAlgo::Sha512, b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            hex(HashAlgo::Sha3_256, b""),
            "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
        );
        assert_eq!(
            hex(HashAlgo::Sha3_256, b"abc"),
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
        assert_eq!(
            hex(HashAlgo::Sha3_512, b"abc"),
            "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
        );
    }

    #[test]
    fn blake3_multi_chunk_streaming_matches_one_shot() {
        let data: Vec<u8> = (0..2049u32).map(|i| (i % 251) as u8).collect();
        let expected = digest(HashAlgo::Blake3, &data);
        assert_eq!(expected.len(), 32);
        for step in [1usize, 63, 64, 512, 1023, 1024, 1025] {
            let mut h = StreamHasher::new(HashAlgo::Blake3);
            for chunk in data.chunks(step) {
                h.update(chunk);
            }
            assert_eq!(h.finish(), expected, "step {step}");
        }
    }

    #[test]
    fn streaming_matches_one_shot_for_every_algorithm() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 31 % 251) as u8).collect();
        for algo in HashAlgo::ALL {
            let one_shot = digest(algo, &data);
            for chunk in [1usize, 7, 63, 64, 65, 135, 136, 137, 1000] {
                let mut hasher = StreamHasher::new(algo);
                for piece in data.chunks(chunk) {
                    hasher.update(piece);
                }
                assert_eq!(hasher.finish(), one_shot, "{algo:?} chunk {chunk}");
            }
        }
    }

    #[test]
    fn parse_round_trips_keys() {
        for algo in HashAlgo::ALL {
            assert_eq!(HashAlgo::parse(algo.key()), algo);
        }
        assert_eq!(HashAlgo::parse("b3"), HashAlgo::Blake3);
        assert_eq!(HashAlgo::parse("garbage"), HashAlgo::Xxh64);
    }
}
