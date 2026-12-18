//! Pure safe Rust WebCrypto (`globalThis.crypto.subtle`) implementation for Nirvana.
//!
//! Zero `unsafe` (`#![forbid(unsafe_code)]`), implementing:
//! - FIPS 180-4 SHA-1, SHA-256, SHA-384, SHA-512
//! - RFC 2104 HMAC (constant-time verification)
//! - RFC 2898 PBKDF2
//! - RFC 5869 HKDF
//! - FIPS 197 AES-128, AES-192, AES-256 block cipher
//! - NIST SP 800-38D AES-GCM (GF(2^128) GHASH authenticated encryption, arbitrary IV length)
//! - NIST SP 800-38A AES-CBC (PKCS#7 padding) & AES-CTR (configurable 1..=128-bit counter)
//! - WebCrypto `CryptoKey`, `SubtleCrypto` (`digest`, `importKey`, `exportKey`, `generateKey`,
//!   `encrypt`, `decrypt`, `sign`, `verify`, `deriveBits`, `deriveKey`), and `crypto.randomUUID()`.

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;

use priti12::typed_array::{bytes_of, new_array_buffer};
use priti12::{Value, Vm};

use crate::host::{
    R, arg, arg_num, arg_str, array, eval_cached_prelude, get, global_set, host_fn, js_str,
    plain_object, to_str,
};

// ============================================================================
// 1. Error Types, Constant-Time Equality, CSPRNG & Base64URL
// ============================================================================

/// WebCrypto DOMException error categories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    NotSupportedError(String),
    DataError(String),
    OperationError(String),
    InvalidAccessError(String),
    TypeError(String),
}

impl CryptoError {
    pub fn dom_name(&self) -> &'static str {
        match self {
            Self::NotSupportedError(_) => "NotSupportedError",
            Self::DataError(_) => "DataError",
            Self::OperationError(_) => "OperationError",
            Self::InvalidAccessError(_) => "InvalidAccessError",
            Self::TypeError(_) => "TypeError",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotSupportedError(m)
            | Self::DataError(m)
            | Self::OperationError(m)
            | Self::InvalidAccessError(m)
            | Self::TypeError(m) => m,
        }
    }
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.dom_name(), self.message())
    }
}

impl std::error::Error for CryptoError {}

/// Constant-time byte-slice equality to avoid timing side-channels in HMAC and GCM tag checks.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Fills `out` with fresh OS-seeded random bytes whitened through SHA-256 counter mode.
pub fn fill_random_bytes(out: &mut [u8]) {
    if out.is_empty() {
        return;
    }
    // Gather 32 bytes of fresh OS entropy from 4 independent RandomState seeds.
    let mut seed = [0u8; 32];
    for chunk in seed.as_chunks_mut::<8>().0 {
        let word = RandomState::new().build_hasher().finish().to_le_bytes();
        chunk.copy_from_slice(&word);
    }
    let mut counter: u64 = 0;
    let mut written = 0;
    while written < out.len() {
        let mut h = Sha256::new();
        h.update(&seed);
        h.update(&counter.to_be_bytes());
        let block = h.finalize();
        let take = (out.len() - written).min(32);
        out[written..written + take].copy_from_slice(&block[..take]);
        written += take;
        counter = counter.wrapping_add(1);
    }
}

/// Generates an RFC 4122 version 4 UUID string (`xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`).
pub fn random_uuid_v4() -> String {
    let mut b = [0u8; 16];
    fill_random_bytes(&mut b);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Base64URL encoding without padding (RFC 4648 §5), used for JWK symmetric key `"k"`.
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

/// Base64URL decoding (RFC 4648 §5, optional `=` padding tolerated).
pub fn base64url_decode(input: &str) -> Result<Vec<u8>, CryptoError> {
    let trimmed = input.trim().trim_end_matches('=');
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => {
                return Err(CryptoError::DataError(
                    "invalid Base64URL character in JWK key data".into(),
                ))
            }
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return Err(CryptoError::DataError("invalid Base64URL length".into()));
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
        out.push(((n >> 16) & 0xFF) as u8);
    } else if rem == 3 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12) | ((vals[i + 2] as u32) << 6);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
    }
    Ok(out)
}

// ============================================================================
// 2. FIPS 180-4 SHA-1, SHA-256, SHA-384, SHA-512
// ============================================================================

/// Supported WebCrypto hash algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HashAlgorithm {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlgorithm {
    pub fn parse(name: &str) -> Result<Self, CryptoError> {
        match name.trim().to_ascii_uppercase().as_str() {
            "SHA-1" => Ok(Self::Sha1),
            "SHA-256" => Ok(Self::Sha256),
            "SHA-384" => Ok(Self::Sha384),
            "SHA-512" => Ok(Self::Sha512),
            other => Err(CryptoError::NotSupportedError(format!(
                "unsupported digest algorithm: {other}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
        }
    }

    pub fn block_size(self) -> usize {
        match self {
            Self::Sha1 | Self::Sha256 => 64,
            Self::Sha384 | Self::Sha512 => 128,
        }
    }

    pub fn output_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => sha1(data).to_vec(),
            Self::Sha256 => sha256(data).to_vec(),
            Self::Sha384 => sha384(data).to_vec(),
            Self::Sha512 => sha512(data).to_vec(),
        }
    }
}

/// FIPS 180-4 SHA-1 (160-bit) streaming hasher.
#[derive(Debug, Clone)]
pub struct Sha1 {
    state: [u32; 5],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1 {
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut i = 0;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            i += take;
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while i + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[i..i + 64]);
            self.compress(&block);
            i += 64;
        }
        if i < data.len() {
            let rem = data.len() - i;
            self.buf[..rem].copy_from_slice(&data[i..]);
            self.buf_len = rem;
        }
    }

    pub fn finalize(mut self) -> [u8; 20] {
        let total_bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 20];
        for (idx, word) in self.state.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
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
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize()
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// FIPS 180-4 SHA-256 streaming hasher.
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut i = 0;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            i += take;
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while i + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[i..i + 64]);
            self.compress(&block);
            i += 64;
        }
        if i < data.len() {
            let rem = data.len() - i;
            self.buf[..rem].copy_from_slice(&data[i..]);
            self.buf_len = rem;
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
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

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

/// Internal SHA-512 core shared by FIPS 180-4 SHA-512 and SHA-384.
#[derive(Debug, Clone)]
struct Sha512Core {
    state: [u64; 8],
    buf: [u8; 128],
    buf_len: usize,
    total_bits: u128,
}

impl Sha512Core {
    fn new(iv: [u64; 8]) -> Self {
        Self {
            state: iv,
            buf: [0u8; 128],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u128) * 8);
        let mut i = 0;
        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            i += take;
            if self.buf_len == 128 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while i + 128 <= data.len() {
            let mut block = [0u8; 128];
            block.copy_from_slice(&data[i..i + 128]);
            self.compress(&block);
            i += 128;
        }
        if i < data.len() {
            let rem = data.len() - i;
            self.buf[..rem].copy_from_slice(&data[i..]);
            self.buf_len = rem;
        }
    }

    fn finalize_raw(mut self) -> [u8; 64] {
        let total_bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 112 {
            self.buf[self.buf_len..128].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..112].fill(0);
        }
        self.buf[112..128].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 64];
        for (idx, word) in self.state.iter().enumerate() {
            out[idx * 8..idx * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 128]) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes([
                block[i * 8],
                block[i * 8 + 1],
                block[i * 8 + 2],
                block[i * 8 + 3],
                block[i * 8 + 4],
                block[i * 8 + 5],
                block[i * 8 + 6],
                block[i * 8 + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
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

/// FIPS 180-4 SHA-384 streaming hasher.
#[derive(Debug, Clone)]
pub struct Sha384(Sha512Core);

impl Default for Sha384 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha384 {
    pub fn new() -> Self {
        Self(Sha512Core::new([
            0xcbbb9d5dc1059ed8, 0x629a292a367cd507, 0x9159015a3070dd17, 0x152fecd8f70e5939,
            0x67332667ffc00b31, 0x8eb44a8768581511, 0xdb0c2e0d64f98fa7, 0x47b5481dbefa4fa4,
        ]))
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> [u8; 48] {
        let raw = self.0.finalize_raw();
        let mut out = [0u8; 48];
        out.copy_from_slice(&raw[..48]);
        out
    }
}

pub fn sha384(data: &[u8]) -> [u8; 48] {
    let mut h = Sha384::new();
    h.update(data);
    h.finalize()
}

/// FIPS 180-4 SHA-512 streaming hasher.
#[derive(Debug, Clone)]
pub struct Sha512(Sha512Core);

impl Default for Sha512 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha512 {
    pub fn new() -> Self {
        Self(Sha512Core::new([
            0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
            0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
        ]))
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> [u8; 64] {
        self.0.finalize_raw()
    }
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut h = Sha512::new();
    h.update(data);
    h.finalize()
}

// ============================================================================
// 3. RFC 2104 HMAC, RFC 2898 PBKDF2, RFC 5869 HKDF
// ============================================================================

/// RFC 2104 HMAC(H, K, m) = H((K' XOR opad) || H((K' XOR ipad) || m)).
pub fn hmac(hash: HashAlgorithm, key: &[u8], data: &[u8]) -> Vec<u8> {
    let bs = hash.block_size();
    let mut k_prime = vec![0u8; bs];
    if key.len() > bs {
        let hashed = hash.digest(key);
        k_prime[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k_prime[..key.len()].copy_from_slice(key);
    }

    let mut inner_input = Vec::with_capacity(bs + data.len());
    for &b in &k_prime {
        inner_input.push(b ^ 0x36);
    }
    inner_input.extend_from_slice(data);
    let inner_hash = hash.digest(&inner_input);

    let mut outer_input = Vec::with_capacity(bs + inner_hash.len());
    for &b in &k_prime {
        outer_input.push(b ^ 0x5C);
    }
    outer_input.extend_from_slice(&inner_hash);
    hash.digest(&outer_input)
}

/// Constant-time HMAC verification.
pub fn hmac_verify(hash: HashAlgorithm, key: &[u8], data: &[u8], signature: &[u8]) -> bool {
    let expected = hmac(hash, key, data);
    ct_eq(&expected, signature)
}

/// RFC 2898 PBKDF2-HMAC key derivation returning `length_bits / 8` bytes.
pub fn pbkdf2_derive_bits(
    hash: HashAlgorithm,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    length_bits: usize,
) -> Result<Vec<u8>, CryptoError> {
    if iterations == 0 {
        return Err(CryptoError::OperationError(
            "PBKDF2 iterations must be greater than 0".into(),
        ));
    }
    if length_bits == 0 || !length_bits.is_multiple_of(8) {
        return Err(CryptoError::OperationError(
            "PBKDF2 derived length must be a positive multiple of 8 bits".into(),
        ));
    }
    let dk_len = length_bits / 8;
    let h_len = hash.output_len();
    let blocks = dk_len.div_ceil(h_len);
    let mut out = Vec::with_capacity(blocks * h_len);

    for block_idx in 1..=(blocks as u32) {
        let mut salt_block = Vec::with_capacity(salt.len() + 4);
        salt_block.extend_from_slice(salt);
        salt_block.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac(hash, password, &salt_block);
        let mut t = u.clone();
        for _ in 1..iterations {
            u = hmac(hash, password, &u);
            for (ti, &ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= ui;
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(dk_len);
    Ok(out)
}

/// RFC 5869 §2.2 HKDF-Extract(salt, IKM) -> PRK.
pub fn hkdf_extract(hash: HashAlgorithm, salt: &[u8], ikm: &[u8]) -> Vec<u8> {
    if salt.is_empty() {
        let zeros = vec![0u8; hash.output_len()];
        hmac(hash, &zeros, ikm)
    } else {
        hmac(hash, salt, ikm)
    }
}

/// RFC 5869 §2.3 HKDF-Expand(PRK, info, L) -> OKM.
pub fn hkdf_expand(
    hash: HashAlgorithm,
    prk: &[u8],
    info: &[u8],
    length_bytes: usize,
) -> Result<Vec<u8>, CryptoError> {
    let h_len = hash.output_len();
    if length_bytes > 255 * h_len {
        return Err(CryptoError::OperationError(format!(
            "HKDF requested length {length_bytes} exceeds 255 * HashLen ({})",
            255 * h_len
        )));
    }
    if length_bytes == 0 {
        return Ok(Vec::new());
    }
    let n = length_bytes.div_ceil(h_len);
    let mut okm = Vec::with_capacity(n * h_len);
    let mut prev: Vec<u8> = Vec::new();
    for counter in 1..=(n as u8) {
        let mut input = Vec::with_capacity(prev.len() + info.len() + 1);
        input.extend_from_slice(&prev);
        input.extend_from_slice(info);
        input.push(counter);
        prev = hmac(hash, prk, &input);
        okm.extend_from_slice(&prev);
    }
    okm.truncate(length_bytes);
    Ok(okm)
}

/// RFC 5869 full HKDF (Extract + Expand) returning `length_bits / 8` bytes.
pub fn hkdf_derive_bits(
    hash: HashAlgorithm,
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    length_bits: usize,
) -> Result<Vec<u8>, CryptoError> {
    if !length_bits.is_multiple_of(8) {
        return Err(CryptoError::OperationError(
            "HKDF derived length must be a multiple of 8 bits".into(),
        ));
    }
    let prk = hkdf_extract(hash, salt, ikm);
    hkdf_expand(hash, &prk, info, length_bits / 8)
}

// ============================================================================
// 4. FIPS 197 AES-128 / AES-192 / AES-256 Block Cipher
// ============================================================================

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const AES_RCON: [u8; 11] = [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(a: u8) -> u8 {
    let hi = a & 0x80;
    let shifted = a << 1;
    if hi != 0 { shifted ^ 0x1b } else { shifted }
}

#[inline]
fn gf256_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

/// FIPS 197 AES-128 / AES-192 / AES-256 block cipher.
#[derive(Debug, Clone)]
pub struct AesCipher {
    rounds: usize,
    round_keys: Vec<[u8; 16]>,
}

impl AesCipher {
    pub fn new(key: &[u8]) -> Result<Self, CryptoError> {
        let (nk, rounds) = match key.len() {
            16 => (4usize, 10usize),
            24 => (6usize, 12usize),
            32 => (8usize, 14usize),
            other => {
                return Err(CryptoError::DataError(format!(
                    "AES key length must be 128, 192, or 256 bits (got {} bits)",
                    other * 8
                )))
            }
        };

        let total_words = 4 * (rounds + 1);
        let mut w = vec![[0u8; 4]; total_words];
        for i in 0..nk {
            w[i].copy_from_slice(&key[i * 4..i * 4 + 4]);
        }
        for i in nk..total_words {
            let mut temp = w[i - 1];
            if i % nk == 0 {
                temp.rotate_left(1);
                for b in &mut temp {
                    *b = AES_SBOX[*b as usize];
                }
                temp[0] ^= AES_RCON[i / nk];
            } else if nk > 6 && i % nk == 4 {
                for b in &mut temp {
                    *b = AES_SBOX[*b as usize];
                }
            }
            for j in 0..4 {
                w[i][j] = w[i - nk][j] ^ temp[j];
            }
        }

        let mut round_keys = Vec::with_capacity(rounds + 1);
        for r in 0..=rounds {
            let mut rk = [0u8; 16];
            for col in 0..4 {
                rk[col * 4..col * 4 + 4].copy_from_slice(&w[r * 4 + col]);
            }
            round_keys.push(rk);
        }

        Ok(Self { rounds, round_keys })
    }

    /// Encrypts a single 16-byte AES block.
    pub fn encrypt_block(&self, input: [u8; 16]) -> [u8; 16] {
        let mut s = input;
        Self::add_round_key(&mut s, &self.round_keys[0]);

        for rk in &self.round_keys[1..self.rounds] {
            Self::sub_bytes(&mut s);
            Self::shift_rows(&mut s);
            Self::mix_columns(&mut s);
            Self::add_round_key(&mut s, rk);
        }

        Self::sub_bytes(&mut s);
        Self::shift_rows(&mut s);
        Self::add_round_key(&mut s, &self.round_keys[self.rounds]);
        s
    }

    /// Decrypts a single 16-byte AES block.
    pub fn decrypt_block(&self, input: [u8; 16]) -> [u8; 16] {
        let mut s = input;
        Self::add_round_key(&mut s, &self.round_keys[self.rounds]);

        for r in (1..self.rounds).rev() {
            Self::inv_shift_rows(&mut s);
            Self::inv_sub_bytes(&mut s);
            Self::add_round_key(&mut s, &self.round_keys[r]);
            Self::inv_mix_columns(&mut s);
        }

        Self::inv_shift_rows(&mut s);
        Self::inv_sub_bytes(&mut s);
        Self::add_round_key(&mut s, &self.round_keys[0]);
        s
    }

    #[inline]
    fn add_round_key(s: &mut [u8; 16], rk: &[u8; 16]) {
        for i in 0..16 {
            s[i] ^= rk[i];
        }
    }

    #[inline]
    fn sub_bytes(s: &mut [u8; 16]) {
        for b in s.iter_mut() {
            *b = AES_SBOX[*b as usize];
        }
    }

    #[inline]
    fn inv_sub_bytes(s: &mut [u8; 16]) {
        for b in s.iter_mut() {
            *b = AES_INV_SBOX[*b as usize];
        }
    }

    #[inline]
    fn shift_rows(s: &mut [u8; 16]) {
        // Row 1: shift left 1
        let t = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t;
        // Row 2: shift left 2
        s.swap(2, 10);
        s.swap(6, 14);
        // Row 3: shift left 3 (= right 1)
        let t = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t;
    }

    #[inline]
    fn inv_shift_rows(s: &mut [u8; 16]) {
        // Row 1: shift right 1
        let t = s[13];
        s[13] = s[9];
        s[9] = s[5];
        s[5] = s[1];
        s[1] = t;
        // Row 2: shift right 2
        s.swap(2, 10);
        s.swap(6, 14);
        // Row 3: shift right 3 (= left 1)
        let t = s[3];
        s[3] = s[7];
        s[7] = s[11];
        s[11] = s[15];
        s[15] = t;
    }

    #[inline]
    fn mix_columns(s: &mut [u8; 16]) {
        for c in 0..4 {
            let i = c * 4;
            let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            let t = a0 ^ a1 ^ a2 ^ a3;
            s[i] = a0 ^ t ^ xtime(a0 ^ a1);
            s[i + 1] = a1 ^ t ^ xtime(a1 ^ a2);
            s[i + 2] = a2 ^ t ^ xtime(a2 ^ a3);
            s[i + 3] = a3 ^ t ^ xtime(a3 ^ a0);
        }
    }

    #[inline]
    fn inv_mix_columns(s: &mut [u8; 16]) {
        for c in 0..4 {
            let i = c * 4;
            let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            s[i] = gf256_mul(a0, 0x0e)
                ^ gf256_mul(a1, 0x0b)
                ^ gf256_mul(a2, 0x0d)
                ^ gf256_mul(a3, 0x09);
            s[i + 1] = gf256_mul(a0, 0x09)
                ^ gf256_mul(a1, 0x0e)
                ^ gf256_mul(a2, 0x0b)
                ^ gf256_mul(a3, 0x0d);
            s[i + 2] = gf256_mul(a0, 0x0d)
                ^ gf256_mul(a1, 0x09)
                ^ gf256_mul(a2, 0x0e)
                ^ gf256_mul(a3, 0x0b);
            s[i + 3] = gf256_mul(a0, 0x0b)
                ^ gf256_mul(a1, 0x0d)
                ^ gf256_mul(a2, 0x09)
                ^ gf256_mul(a3, 0x0e);
        }
    }
}

// ============================================================================
// 5. NIST SP 800-38D AES-GCM, SP 800-38A AES-CBC & AES-CTR
// ============================================================================

/// Multiplication in GF(2^128) per NIST SP 800-38D §6.3 (polynomial x^128 + x^7 + x^2 + x + 1).
fn gf128_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xE100_0000_0000_0000_0000_0000_0000_0000;
    let mut z: u128 = 0;
    let mut v: u128 = y;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= R;
        }
    }
    z
}

fn ghash_update(h: u128, y: &mut u128, data: &[u8]) {
    let mut i = 0;
    while i < data.len() {
        let mut block = [0u8; 16];
        let take = (data.len() - i).min(16);
        block[..take].copy_from_slice(&data[i..i + take]);
        *y = gf128_mul(*y ^ u128::from_be_bytes(block), h);
        i += 16;
    }
}

fn ghash(h_bytes: [u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let h = u128::from_be_bytes(h_bytes);
    let mut y: u128 = 0;
    ghash_update(h, &mut y, aad);
    ghash_update(h, &mut y, ciphertext);
    let mut len_block = [0u8; 16];
    len_block[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_block[8..].copy_from_slice(&((ciphertext.len() as u64) * 8).to_be_bytes());
    y = gf128_mul(y ^ u128::from_be_bytes(len_block), h);
    y.to_be_bytes()
}

fn inc32(counter: &mut [u8; 16]) {
    let mut n = u32::from_be_bytes([counter[12], counter[13], counter[14], counter[15]]);
    n = n.wrapping_add(1);
    counter[12..16].copy_from_slice(&n.to_be_bytes());
}

fn gctr(cipher: &AesCipher, icb: [u8; 16], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut cb = icb;
    let mut i = 0;
    while i < input.len() {
        let ks = cipher.encrypt_block(cb);
        let take = (input.len() - i).min(16);
        for j in 0..take {
            out.push(input[i + j] ^ ks[j]);
        }
        inc32(&mut cb);
        i += take;
    }
    out
}

fn compute_j0(h: [u8; 16], iv: &[u8]) -> [u8; 16] {
    if iv.len() == 12 {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        j0
    } else {
        ghash(h, &[], iv)
    }
}

fn validate_gcm_tag_bits(tag_length_bits: usize) -> Result<usize, CryptoError> {
    match tag_length_bits {
        32 | 64 | 96 | 104 | 112 | 120 | 128 => Ok(tag_length_bits / 8),
        _ => Err(CryptoError::OperationError(format!(
            "AES-GCM invalid tagLength: {tag_length_bits} bits"
        ))),
    }
}

/// NIST SP 800-38D AES-GCM authenticated encryption.
/// Returns `ciphertext || tag` (with `tag_length_bits / 8` trailing tag bytes).
pub fn aes_gcm_encrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    plaintext: &[u8],
    tag_length_bits: usize,
) -> Result<Vec<u8>, CryptoError> {
    if iv.is_empty() {
        return Err(CryptoError::OperationError(
            "AES-GCM IV must not be empty".into(),
        ));
    }
    let tag_bytes = validate_gcm_tag_bits(tag_length_bits)?;
    let cipher = AesCipher::new(key)?;
    let h = cipher.encrypt_block([0u8; 16]);
    let j0 = compute_j0(h, iv);
    let mut icb = j0;
    inc32(&mut icb);
    let mut ciphertext = gctr(&cipher, icb, plaintext);
    let s = ghash(h, aad, &ciphertext);
    let full_tag = gctr(&cipher, j0, &s);
    ciphertext.extend_from_slice(&full_tag[..tag_bytes]);
    Ok(ciphertext)
}

/// NIST SP 800-38D AES-GCM authenticated decryption.
/// Expects `ciphertext || tag`; rejects any tampered ciphertext, AAD, IV, or tag with `OperationError`.
pub fn aes_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    ciphertext_with_tag: &[u8],
    tag_length_bits: usize,
) -> Result<Vec<u8>, CryptoError> {
    if iv.is_empty() {
        return Err(CryptoError::OperationError(
            "AES-GCM IV must not be empty".into(),
        ));
    }
    let tag_bytes = validate_gcm_tag_bits(tag_length_bits)?;
    if ciphertext_with_tag.len() < tag_bytes {
        return Err(CryptoError::OperationError(
            "AES-GCM ciphertext shorter than authentication tag".into(),
        ));
    }
    let ct_len = ciphertext_with_tag.len() - tag_bytes;
    let (ciphertext, provided_tag) = ciphertext_with_tag.split_at(ct_len);

    let cipher = AesCipher::new(key)?;
    let h = cipher.encrypt_block([0u8; 16]);
    let j0 = compute_j0(h, iv);
    let s = ghash(h, aad, ciphertext);
    let expected_full_tag = gctr(&cipher, j0, &s);

    if !ct_eq(&expected_full_tag[..tag_bytes], provided_tag) {
        return Err(CryptoError::OperationError(
            "AES-GCM authentication tag verification failed".into(),
        ));
    }

    let mut icb = j0;
    inc32(&mut icb);
    Ok(gctr(&cipher, icb, ciphertext))
}

/// NIST SP 800-38A AES-CBC encryption with PKCS#7 padding.
pub fn aes_cbc_encrypt(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if iv.len() != 16 {
        return Err(CryptoError::OperationError(format!(
            "AES-CBC IV must be 16 bytes (got {})",
            iv.len()
        )));
    }
    let cipher = AesCipher::new(key)?;
    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = Vec::with_capacity(plaintext.len() + pad_len);
    padded.extend_from_slice(plaintext);
    padded.resize(plaintext.len() + pad_len, pad_len as u8);

    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    let mut out = Vec::with_capacity(padded.len());

    for chunk in padded.as_chunks::<16>().0 {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        let enc = cipher.encrypt_block(block);
        out.extend_from_slice(&enc);
        prev = enc;
    }
    Ok(out)
}

/// NIST SP 800-38A AES-CBC decryption with strict PKCS#7 unpadding validation.
pub fn aes_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if iv.len() != 16 {
        return Err(CryptoError::OperationError(format!(
            "AES-CBC IV must be 16 bytes (got {})",
            iv.len()
        )));
    }
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(CryptoError::OperationError(
            "AES-CBC ciphertext length must be a non-zero multiple of 16 bytes".into(),
        ));
    }
    let cipher = AesCipher::new(key)?;
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    let mut out = Vec::with_capacity(ciphertext.len());

    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut ct_block = [0u8; 16];
        ct_block.copy_from_slice(chunk);
        let dec = cipher.decrypt_block(ct_block);
        for i in 0..16 {
            out.push(dec[i] ^ prev[i]);
        }
        prev = ct_block;
    }

    let pad = *out.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return Err(CryptoError::OperationError(
            "AES-CBC invalid PKCS#7 padding".into(),
        ));
    }
    let mut bad: u8 = 0;
    for &b in &out[out.len() - pad..] {
        bad |= b ^ (pad as u8);
    }
    if bad != 0 {
        return Err(CryptoError::OperationError(
            "AES-CBC invalid PKCS#7 padding".into(),
        ));
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

/// Increments the rightmost `length_bits` (1..=128) of a 128-bit big-endian counter block
/// modulo `2^length_bits` per WebCrypto §28.4 (AES-CTR).
fn increment_ctr_block(block: &mut [u8; 16], length_bits: u32) {
    let val = u128::from_be_bytes(*block);
    let next = if length_bits == 128 {
        val.wrapping_add(1)
    } else {
        let mask = (1u128 << length_bits) - 1;
        let prefix = val & !mask;
        let ctr = val.wrapping_add(1) & mask;
        prefix | ctr
    };
    *block = next.to_be_bytes();
}

/// NIST SP 800-38A / WebCrypto AES-CTR encryption and decryption (symmetric).
pub fn aes_ctr_crypt(
    key: &[u8],
    counter: &[u8],
    length_bits: u32,
    data: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if counter.len() != 16 {
        return Err(CryptoError::OperationError(format!(
            "AES-CTR counter must be 16 bytes (got {})",
            counter.len()
        )));
    }
    if length_bits == 0 || length_bits > 128 {
        return Err(CryptoError::OperationError(format!(
            "AES-CTR counter length must be in 1..=128 bits (got {length_bits})"
        )));
    }
    let cipher = AesCipher::new(key)?;
    let mut cb = [0u8; 16];
    cb.copy_from_slice(counter);
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let ks = cipher.encrypt_block(cb);
        let take = (data.len() - i).min(16);
        for j in 0..take {
            out.push(data[i + j] ^ ks[j]);
        }
        increment_ctr_block(&mut cb, length_bits);
        i += take;
    }
    Ok(out)
}

// ============================================================================
// 6. WebCrypto CryptoKey Store & Realm JS Bindings
// ============================================================================

/// Algorithm metadata stored on a `CryptoKey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAlgorithm {
    AesGcm { length: usize },
    AesCbc { length: usize },
    AesCtr { length: usize },
    Hmac { hash: HashAlgorithm, length: usize },
    Pbkdf2,
    Hkdf,
}

impl KeyAlgorithm {
    pub fn name(&self) -> &'static str {
        match self {
            Self::AesGcm { .. } => "AES-GCM",
            Self::AesCbc { .. } => "AES-CBC",
            Self::AesCtr { .. } => "AES-CTR",
            Self::Hmac { .. } => "HMAC",
            Self::Pbkdf2 => "PBKDF2",
            Self::Hkdf => "HKDF",
        }
    }

    fn jwk_alg(&self) -> Option<&'static str> {
        match self {
            Self::AesGcm { length: 128 } => Some("A128GCM"),
            Self::AesGcm { length: 192 } => Some("A192GCM"),
            Self::AesGcm { length: 256 } => Some("A256GCM"),
            Self::AesCbc { length: 128 } => Some("A128CBC"),
            Self::AesCbc { length: 192 } => Some("A192CBC"),
            Self::AesCbc { length: 256 } => Some("A256CBC"),
            Self::AesCtr { length: 128 } => Some("A128CTR"),
            Self::AesCtr { length: 192 } => Some("A192CTR"),
            Self::AesCtr { length: 256 } => Some("A256CTR"),
            Self::Hmac { hash: HashAlgorithm::Sha1, .. } => Some("HS1"),
            Self::Hmac { hash: HashAlgorithm::Sha256, .. } => Some("HS256"),
            Self::Hmac { hash: HashAlgorithm::Sha384, .. } => Some("HS384"),
            Self::Hmac { hash: HashAlgorithm::Sha512, .. } => Some("HS512"),
            _ => None,
        }
    }
}

/// Stored WebCrypto symmetric/derivation key record.
#[derive(Debug, Clone)]
pub struct CryptoKeyRecord {
    pub id: u64,
    pub key_type: &'static str,
    pub extractable: bool,
    pub algorithm: KeyAlgorithm,
    pub usages: Vec<String>,
    pub raw_bytes: Vec<u8>,
}

impl CryptoKeyRecord {
    pub fn has_usage(&self, usage: &str) -> bool {
        self.usages.iter().any(|u| u == usage)
    }
}

/// Per-realm key store holding opaque `CryptoKey` material outside the JS heap.
#[derive(Debug, Default)]
pub struct CryptoKeyStore {
    next_id: u64,
    keys: HashMap<u64, CryptoKeyRecord>,
}

impl CryptoKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        extractable: bool,
        algorithm: KeyAlgorithm,
        usages: Vec<String>,
        raw_bytes: Vec<u8>,
    ) -> CryptoKeyRecord {
        self.next_id += 1;
        let id = self.next_id;
        let rec = CryptoKeyRecord {
            id,
            key_type: "secret",
            extractable,
            algorithm,
            usages,
            raw_bytes,
        };
        self.keys.insert(id, rec.clone());
        rec
    }

    pub fn get(&self, id: u64) -> Option<&CryptoKeyRecord> {
        self.keys.get(&id)
    }
}

fn throw_crypto_err(vm: &mut Vm, err: CryptoError) -> Value {
    let msg = format!("{}: {}", err.dom_name(), err.message());
    vm.type_error(&msg)
}

/// Extracts raw bytes from an `ArrayBuffer`, `TypedArray`, or `DataView`.
fn extract_buffer_source(vm: &mut Vm, val: &Value) -> Result<Vec<u8>, CryptoError> {
    if let Some(bytes) = bytes_of(vm, val) {
        return Ok(bytes.to_vec());
    }
    // Fallback for plain JS array-like objects (if any).
    if let Value::Object(_) = val {
        let len_v = get(vm, val, "length");
        if let Value::Number(n) = len_v
            && n.is_finite() && n >= 0.0 && n <= (16 * 1024 * 1024) as f64 {
                let len = n as usize;
                let mut out = Vec::with_capacity(len);
                for i in 0..len {
                    let elem = get(vm, val, &i.to_string());
                    let b = vm.to_number(&elem).unwrap_or(0.0) as u8;
                    out.push(b);
                }
                return Ok(out);
            }
    }
    Err(CryptoError::TypeError(
        "expected BufferSource (ArrayBuffer or ArrayBufferView)".into(),
    ))
}

/// Parses a WebCrypto `AlgorithmIdentifier` (either a string `"SHA-256"` or `{ name: "SHA-256", ... }`).
fn extract_algo_name(vm: &mut Vm, val: &Value) -> Result<String, CryptoError> {
    if let Value::String(s) = val {
        return Ok(s.to_string());
    }
    if let Value::Object(_) = val {
        let name_v = get(vm, val, "name");
        if !name_v.is_nullish() {
            let s = to_str(vm, &name_v)
                .map_err(|_| CryptoError::TypeError("invalid algorithm name".into()))?;
            return Ok(s);
        }
    }
    Err(CryptoError::TypeError(
        "algorithm must be a string or object with a name property".into(),
    ))
}

fn extract_hash_algo(vm: &mut Vm, algo_obj: &Value) -> Result<HashAlgorithm, CryptoError> {
    let hash_val = get(vm, algo_obj, "hash");
    let hash_name = extract_algo_name(vm, &hash_val)?;
    HashAlgorithm::parse(&hash_name)
}

fn extract_usages(vm: &mut Vm, val: &Value) -> Result<Vec<String>, CryptoError> {
    let len_v = get(vm, val, "length");
    let len = vm.to_number(&len_v).unwrap_or(0.0) as usize;
    let mut usages = Vec::with_capacity(len);
    for i in 0..len {
        let item = get(vm, val, &i.to_string());
        let s = to_str(vm, &item)
            .map_err(|_| CryptoError::TypeError("invalid key usage".into()))?;
        if !usages.contains(&s) {
            usages.push(s);
        }
    }
    Ok(usages)
}

fn extract_key_id(vm: &mut Vm, val: &Value) -> Result<u64, CryptoError> {
    let id_v = get(vm, val, "__nirvanaKeyId");
    match id_v {
        Value::Number(n) if n.is_finite() && n >= 1.0 => Ok(n as u64),
        _ => Err(CryptoError::TypeError("expected a CryptoKey".into())),
    }
}

fn validate_aes_key_bits(bits: usize) -> Result<usize, CryptoError> {
    match bits {
        128 | 192 | 256 => Ok(bits),
        _ => Err(CryptoError::DataError(format!(
            "AES key length must be 128, 192, or 256 bits (got {bits})"
        ))),
    }
}

fn make_crypto_key_object(vm: &mut Vm, rec: &CryptoKeyRecord) -> Value {
    let algo_obj = match &rec.algorithm {
        KeyAlgorithm::AesGcm { length }
        | KeyAlgorithm::AesCbc { length }
        | KeyAlgorithm::AesCtr { length } => plain_object(
            vm,
            &[
                ("name", js_str(rec.algorithm.name())),
                ("length", Value::Number(*length as f64)),
            ],
        ),
        KeyAlgorithm::Hmac { hash, length } => {
            let hash_obj = plain_object(vm, &[("name", js_str(hash.as_str()))]);
            plain_object(
                vm,
                &[
                    ("name", js_str("HMAC")),
                    ("hash", hash_obj),
                    ("length", Value::Number(*length as f64)),
                ],
            )
        }
        KeyAlgorithm::Pbkdf2 | KeyAlgorithm::Hkdf => {
            plain_object(vm, &[("name", js_str(rec.algorithm.name()))])
        }
    };

    let usage_vals: Vec<Value> = rec.usages.iter().map(|u| js_str(u)).collect();
    let usages_arr = array(vm, usage_vals);

    plain_object(
        vm,
        &[
            ("__nirvanaKeyId", Value::Number(rec.id as f64)),
            ("type", js_str(rec.key_type)),
            ("extractable", Value::Bool(rec.extractable)),
            ("algorithm", algo_obj),
            ("usages", usages_arr),
        ],
    )
}

fn parse_import_algorithm(
    vm: &mut Vm,
    algo_val: &Value,
    key_bytes_len: usize,
) -> Result<KeyAlgorithm, CryptoError> {
    let name = extract_algo_name(vm, algo_val)?.to_ascii_uppercase();
    match name.as_str() {
        "AES-GCM" => {
            let bits = validate_aes_key_bits(key_bytes_len * 8)?;
            Ok(KeyAlgorithm::AesGcm { length: bits })
        }
        "AES-CBC" => {
            let bits = validate_aes_key_bits(key_bytes_len * 8)?;
            Ok(KeyAlgorithm::AesCbc { length: bits })
        }
        "AES-CTR" => {
            let bits = validate_aes_key_bits(key_bytes_len * 8)?;
            Ok(KeyAlgorithm::AesCtr { length: bits })
        }
        "HMAC" => {
            if key_bytes_len == 0 {
                return Err(CryptoError::DataError(
                    "HMAC key must not be empty".into(),
                ));
            }
            let hash = extract_hash_algo(vm, algo_val)?;
            let length_v = get(vm, algo_val, "length");
            let length = if length_v.is_nullish() {
                key_bytes_len * 8
            } else {
                vm.to_number(&length_v).unwrap_or((key_bytes_len * 8) as f64) as usize
            };
            Ok(KeyAlgorithm::Hmac { hash, length })
        }
        "PBKDF2" => Ok(KeyAlgorithm::Pbkdf2),
        "HKDF" => Ok(KeyAlgorithm::Hkdf),
        other => Err(CryptoError::NotSupportedError(format!(
            "unsupported key algorithm: {other}"
        ))),
    }
}

fn parse_derived_key_spec(
    vm: &mut Vm,
    derived_algo_val: &Value,
) -> Result<(KeyAlgorithm, usize), CryptoError> {
    let name = extract_algo_name(vm, derived_algo_val)?.to_ascii_uppercase();
    match name.as_str() {
        "AES-GCM" => {
            let len_v = get(vm, derived_algo_val, "length");
            let len_bits = vm.to_number(&len_v).unwrap_or(0.0) as usize;
            let bits = validate_aes_key_bits(len_bits)?;
            Ok((KeyAlgorithm::AesGcm { length: bits }, bits))
        }
        "AES-CBC" => {
            let len_v = get(vm, derived_algo_val, "length");
            let len_bits = vm.to_number(&len_v).unwrap_or(0.0) as usize;
            let bits = validate_aes_key_bits(len_bits)?;
            Ok((KeyAlgorithm::AesCbc { length: bits }, bits))
        }
        "AES-CTR" => {
            let len_v = get(vm, derived_algo_val, "length");
            let len_bits = vm.to_number(&len_v).unwrap_or(0.0) as usize;
            let bits = validate_aes_key_bits(len_bits)?;
            Ok((KeyAlgorithm::AesCtr { length: bits }, bits))
        }
        "HMAC" => {
            let hash = extract_hash_algo(vm, derived_algo_val)?;
            let len_v = get(vm, derived_algo_val, "length");
            let bits = if len_v.is_nullish() {
                hash.block_size() * 8
            } else {
                let b = vm.to_number(&len_v).unwrap_or(0.0) as usize;
                if b == 0 || !b.is_multiple_of(8) {
                    return Err(CryptoError::OperationError(
                        "HMAC derived key length must be a positive multiple of 8 bits".into(),
                    ));
                }
                b
            };
            Ok((KeyAlgorithm::Hmac { hash, length: bits }, bits))
        }
        other => Err(CryptoError::NotSupportedError(format!(
            "unsupported derivedKeyType: {other}"
        ))),
    }
}

fn compute_derive_bits(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoKeyStore>>,
    algo_val: &Value,
    key_val: &Value,
    length_bits: usize,
    required_usage: &str,
) -> Result<Vec<u8>, CryptoError> {
    let key_id = extract_key_id(vm, key_val)?;
    let rec = store
        .borrow()
        .get(key_id)
        .cloned()
        .ok_or_else(|| CryptoError::DataError("unknown CryptoKey".into()))?;
    if !rec.has_usage(required_usage) {
        return Err(CryptoError::InvalidAccessError(format!(
            "key does not allow '{required_usage}'"
        )));
    }

    let algo_name = extract_algo_name(vm, algo_val)?.to_ascii_uppercase();
    match algo_name.as_str() {
        "PBKDF2" => {
            if !matches!(rec.algorithm, KeyAlgorithm::Pbkdf2) {
                return Err(CryptoError::InvalidAccessError(
                    "PBKDF2 requires a PBKDF2 key".into(),
                ));
            }
            let hash = extract_hash_algo(vm, algo_val)?;
            let salt_v = get(vm, algo_val, "salt");
            let salt = extract_buffer_source(vm, &salt_v)?;
            let iters_v = get(vm, algo_val, "iterations");
            let iters = vm.to_number(&iters_v).unwrap_or(0.0);
            if !iters.is_finite() || iters < 1.0 || iters > u32::MAX as f64 {
                return Err(CryptoError::OperationError(
                    "PBKDF2 iterations must be a positive integer".into(),
                ));
            }
            pbkdf2_derive_bits(hash, &rec.raw_bytes, &salt, iters as u32, length_bits)
        }
        "HKDF" => {
            if !matches!(rec.algorithm, KeyAlgorithm::Hkdf) {
                return Err(CryptoError::InvalidAccessError(
                    "HKDF requires an HKDF key".into(),
                ));
            }
            let hash = extract_hash_algo(vm, algo_val)?;
            let salt_v = get(vm, algo_val, "salt");
            let salt = extract_buffer_source(vm, &salt_v)?;
            let info_v = get(vm, algo_val, "info");
            let info = extract_buffer_source(vm, &info_v)?;
            hkdf_derive_bits(hash, &rec.raw_bytes, &salt, &info, length_bits)
        }
        other => Err(CryptoError::NotSupportedError(format!(
            "unsupported key derivation algorithm: {other}"
        ))),
    }
}

/// Installs the pure safe Rust WebCrypto (`globalThis.crypto.subtle` + `crypto.randomUUID`)
/// into `vm`. Call this right after `crate::webapi::install_web_apis(vm)`.
pub fn install_subtle_crypto(vm: &mut Vm) {
    let store = Rc::new(RefCell::new(CryptoKeyStore::new()));

    // 1. __nirvanaCryptoRandomUUID()
    let uuid_fn = host_fn(vm, "__nirvanaCryptoRandomUUID", 0, |_vm, _this, _args, _| {
        Ok(js_str(&random_uuid_v4()))
    });
    global_set(vm, "__nirvanaCryptoRandomUUID", Value::Object(uuid_fn));

    // 2. __nirvanaSubtleDigest(algorithm, data) -> ArrayBuffer
    let digest_fn = host_fn(vm, "__nirvanaSubtleDigest", 2, |vm, _this, args, _| -> R {
        let algo_v = arg(args, 0);
        let data_v = arg(args, 1);
        let name = extract_algo_name(vm, &algo_v).map_err(|e| throw_crypto_err(vm, e))?;
        let hash = HashAlgorithm::parse(&name).map_err(|e| throw_crypto_err(vm, e))?;
        let data = extract_buffer_source(vm, &data_v).map_err(|e| throw_crypto_err(vm, e))?;
        let out = hash.digest(&data);
        Ok(new_array_buffer(vm, out))
    });
    global_set(vm, "__nirvanaSubtleDigest", Value::Object(digest_fn));

    // 3. __nirvanaSubtleImportKey(format, keyData, algorithm, extractable, keyUsages) -> CryptoKey
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleImportKey", 5, move |vm, _this, args, _| -> R {
            let format = arg_str(vm, args, 0)?.to_ascii_lowercase();
            let key_data_v = arg(args, 1);
            let algo_v = arg(args, 2);
            let extractable = arg(args, 3).truthy();
            let usages_v = arg(args, 4);
            let usages = extract_usages(vm, &usages_v).map_err(|e| throw_crypto_err(vm, e))?;

            let raw_bytes = match format.as_str() {
                "raw" => extract_buffer_source(vm, &key_data_v)
                    .map_err(|e| throw_crypto_err(vm, e))?,
                "jwk" => {
                    let kty_v = get(vm, &key_data_v, "kty");
                    let kty = to_str(vm, &kty_v).unwrap_or_default();
                    if kty != "oct" {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::DataError(format!("unsupported JWK kty '{kty}' (expected 'oct')")),
                        ));
                    }
                    let k_v = get(vm, &key_data_v, "k");
                    let k_str = to_str(vm, &k_v).map_err(|_| {
                        throw_crypto_err(vm, CryptoError::DataError("JWK missing 'k' field".into()))
                    })?;
                    base64url_decode(&k_str).map_err(|e| throw_crypto_err(vm, e))?
                }
                other => {
                    return Err(throw_crypto_err(
                        vm,
                        CryptoError::NotSupportedError(format!("unsupported key format '{other}'")),
                    ));
                }
            };

            let algo = parse_import_algorithm(vm, &algo_v, raw_bytes.len())
                .map_err(|e| throw_crypto_err(vm, e))?;
            if matches!(algo, KeyAlgorithm::Pbkdf2 | KeyAlgorithm::Hkdf) && extractable {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::SyntaxError_or_DataError_extractable(),
                ));
            }
            let rec = st.borrow_mut().insert(extractable, algo, usages, raw_bytes);
            Ok(make_crypto_key_object(vm, &rec))
        });
        global_set(vm, "__nirvanaSubtleImportKey", Value::Object(f));
    }

    // 4. __nirvanaSubtleExportKey(format, key) -> ArrayBuffer | JWK Object
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleExportKey", 2, move |vm, _this, args, _| -> R {
            let format = arg_str(vm, args, 0)?.to_ascii_lowercase();
            let key_v = arg(args, 1);
            let key_id = extract_key_id(vm, &key_v).map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st
                .borrow()
                .get(key_id)
                .cloned()
                .ok_or_else(|| throw_crypto_err(vm, CryptoError::DataError("unknown CryptoKey".into())))?;

            if !rec.extractable {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("key is not extractable".into()),
                ));
            }

            match format.as_str() {
                "raw" => Ok(new_array_buffer(vm, rec.raw_bytes)),
                "jwk" => {
                    let k = base64url_encode(&rec.raw_bytes);
                    let usage_vals: Vec<Value> = rec.usages.iter().map(|u| js_str(u)).collect();
                    let key_ops = array(vm, usage_vals);
                    let mut props = vec![
                        ("kty", js_str("oct")),
                        ("k", js_str(&k)),
                        ("ext", Value::Bool(rec.extractable)),
                        ("key_ops", key_ops),
                    ];
                    if let Some(alg) = rec.algorithm.jwk_alg() {
                        props.push(("alg", js_str(alg)));
                    }
                    Ok(plain_object(vm, &props))
                }
                other => Err(throw_crypto_err(
                    vm,
                    CryptoError::NotSupportedError(format!("unsupported export format '{other}'")),
                )),
            }
        });
        global_set(vm, "__nirvanaSubtleExportKey", Value::Object(f));
    }

    // 5. __nirvanaSubtleGenerateKey(algorithm, extractable, keyUsages) -> CryptoKey
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleGenerateKey", 3, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let extractable = arg(args, 1).truthy();
            let usages_v = arg(args, 2);
            let usages = extract_usages(vm, &usages_v).map_err(|e| throw_crypto_err(vm, e))?;

            let (algo, bits) = parse_derived_key_spec(vm, &algo_v)
                .map_err(|e| throw_crypto_err(vm, e))?;
            let mut raw = vec![0u8; bits / 8];
            fill_random_bytes(&mut raw);
            let rec = st.borrow_mut().insert(extractable, algo, usages, raw);
            Ok(make_crypto_key_object(vm, &rec))
        });
        global_set(vm, "__nirvanaSubtleGenerateKey", Value::Object(f));
    }

    // 6. __nirvanaSubtleEncrypt(algorithm, key, data) -> ArrayBuffer
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleEncrypt", 3, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let data_v = arg(args, 2);

            let key_id = extract_key_id(vm, &key_v).map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st
                .borrow()
                .get(key_id)
                .cloned()
                .ok_or_else(|| throw_crypto_err(vm, CryptoError::DataError("unknown CryptoKey".into())))?;
            if !rec.has_usage("encrypt") {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("key does not allow 'encrypt'".into()),
                ));
            }
            let plaintext = extract_buffer_source(vm, &data_v).map_err(|e| throw_crypto_err(vm, e))?;
            let name = extract_algo_name(vm, &algo_v)
                .map_err(|e| throw_crypto_err(vm, e))?
                .to_ascii_uppercase();

            let out = match name.as_str() {
                "AES-GCM" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesGcm { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-GCM)".into()),
                        ));
                    }
                    let iv_v = get(vm, &algo_v, "iv");
                    let iv = extract_buffer_source(vm, &iv_v).map_err(|e| throw_crypto_err(vm, e))?;
                    let aad_v = get(vm, &algo_v, "additionalData");
                    let aad = if aad_v.is_nullish() {
                        Vec::new()
                    } else {
                        extract_buffer_source(vm, &aad_v).map_err(|e| throw_crypto_err(vm, e))?
                    };
                    let tag_v = get(vm, &algo_v, "tagLength");
                    let tag_bits = if tag_v.is_nullish() {
                        128
                    } else {
                        vm.to_number(&tag_v).unwrap_or(128.0) as usize
                    };
                    aes_gcm_encrypt(&rec.raw_bytes, &iv, &aad, &plaintext, tag_bits)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                "AES-CBC" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesCbc { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-CBC)".into()),
                        ));
                    }
                    let iv_v = get(vm, &algo_v, "iv");
                    let iv = extract_buffer_source(vm, &iv_v).map_err(|e| throw_crypto_err(vm, e))?;
                    aes_cbc_encrypt(&rec.raw_bytes, &iv, &plaintext)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                "AES-CTR" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesCtr { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-CTR)".into()),
                        ));
                    }
                    let ctr_v = get(vm, &algo_v, "counter");
                    let ctr = extract_buffer_source(vm, &ctr_v).map_err(|e| throw_crypto_err(vm, e))?;
                    let len_v = get(vm, &algo_v, "length");
                    let len_bits = vm.to_number(&len_v).unwrap_or(0.0) as u32;
                    aes_ctr_crypt(&rec.raw_bytes, &ctr, len_bits, &plaintext)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                other => {
                    return Err(throw_crypto_err(
                        vm,
                        CryptoError::NotSupportedError(format!("unsupported encrypt algorithm: {other}")),
                    ));
                }
            };
            Ok(new_array_buffer(vm, out))
        });
        global_set(vm, "__nirvanaSubtleEncrypt", Value::Object(f));
    }

    // 7. __nirvanaSubtleDecrypt(algorithm, key, data) -> ArrayBuffer
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleDecrypt", 3, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let data_v = arg(args, 2);

            let key_id = extract_key_id(vm, &key_v).map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st
                .borrow()
                .get(key_id)
                .cloned()
                .ok_or_else(|| throw_crypto_err(vm, CryptoError::DataError("unknown CryptoKey".into())))?;
            if !rec.has_usage("decrypt") {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("key does not allow 'decrypt'".into()),
                ));
            }
            let ciphertext = extract_buffer_source(vm, &data_v).map_err(|e| throw_crypto_err(vm, e))?;
            let name = extract_algo_name(vm, &algo_v)
                .map_err(|e| throw_crypto_err(vm, e))?
                .to_ascii_uppercase();

            let out = match name.as_str() {
                "AES-GCM" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesGcm { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-GCM)".into()),
                        ));
                    }
                    let iv_v = get(vm, &algo_v, "iv");
                    let iv = extract_buffer_source(vm, &iv_v).map_err(|e| throw_crypto_err(vm, e))?;
                    let aad_v = get(vm, &algo_v, "additionalData");
                    let aad = if aad_v.is_nullish() {
                        Vec::new()
                    } else {
                        extract_buffer_source(vm, &aad_v).map_err(|e| throw_crypto_err(vm, e))?
                    };
                    let tag_v = get(vm, &algo_v, "tagLength");
                    let tag_bits = if tag_v.is_nullish() {
                        128
                    } else {
                        vm.to_number(&tag_v).unwrap_or(128.0) as usize
                    };
                    aes_gcm_decrypt(&rec.raw_bytes, &iv, &aad, &ciphertext, tag_bits)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                "AES-CBC" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesCbc { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-CBC)".into()),
                        ));
                    }
                    let iv_v = get(vm, &algo_v, "iv");
                    let iv = extract_buffer_source(vm, &iv_v).map_err(|e| throw_crypto_err(vm, e))?;
                    aes_cbc_decrypt(&rec.raw_bytes, &iv, &ciphertext)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                "AES-CTR" => {
                    if !matches!(rec.algorithm, KeyAlgorithm::AesCtr { .. }) {
                        return Err(throw_crypto_err(
                            vm,
                            CryptoError::InvalidAccessError("key algorithm mismatch (expected AES-CTR)".into()),
                        ));
                    }
                    let ctr_v = get(vm, &algo_v, "counter");
                    let ctr = extract_buffer_source(vm, &ctr_v).map_err(|e| throw_crypto_err(vm, e))?;
                    let len_v = get(vm, &algo_v, "length");
                    let len_bits = vm.to_number(&len_v).unwrap_or(0.0) as u32;
                    aes_ctr_crypt(&rec.raw_bytes, &ctr, len_bits, &ciphertext)
                        .map_err(|e| throw_crypto_err(vm, e))?
                }
                other => {
                    return Err(throw_crypto_err(
                        vm,
                        CryptoError::NotSupportedError(format!("unsupported decrypt algorithm: {other}")),
                    ));
                }
            };
            Ok(new_array_buffer(vm, out))
        });
        global_set(vm, "__nirvanaSubtleDecrypt", Value::Object(f));
    }

    // 8. __nirvanaSubtleSign(algorithm, key, data) -> ArrayBuffer
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleSign", 3, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let data_v = arg(args, 2);

            let key_id = extract_key_id(vm, &key_v).map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st
                .borrow()
                .get(key_id)
                .cloned()
                .ok_or_else(|| throw_crypto_err(vm, CryptoError::DataError("unknown CryptoKey".into())))?;
            if !rec.has_usage("sign") {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("key does not allow 'sign'".into()),
                ));
            }
            let name = extract_algo_name(vm, &algo_v)
                .map_err(|e| throw_crypto_err(vm, e))?
                .to_ascii_uppercase();
            if name != "HMAC" {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::NotSupportedError(format!("unsupported sign algorithm: {name}")),
                ));
            }
            let KeyAlgorithm::Hmac { hash, .. } = rec.algorithm else {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("HMAC sign requires an HMAC key".into()),
                ));
            };
            let data = extract_buffer_source(vm, &data_v).map_err(|e| throw_crypto_err(vm, e))?;
            let mac = hmac(hash, &rec.raw_bytes, &data);
            Ok(new_array_buffer(vm, mac))
        });
        global_set(vm, "__nirvanaSubtleSign", Value::Object(f));
    }

    // 9. __nirvanaSubtleVerify(algorithm, key, signature, data) -> boolean
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleVerify", 4, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let sig_v = arg(args, 2);
            let data_v = arg(args, 3);

            let key_id = extract_key_id(vm, &key_v).map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st
                .borrow()
                .get(key_id)
                .cloned()
                .ok_or_else(|| throw_crypto_err(vm, CryptoError::DataError("unknown CryptoKey".into())))?;
            if !rec.has_usage("verify") {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("key does not allow 'verify'".into()),
                ));
            }
            let name = extract_algo_name(vm, &algo_v)
                .map_err(|e| throw_crypto_err(vm, e))?
                .to_ascii_uppercase();
            if name != "HMAC" {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::NotSupportedError(format!("unsupported verify algorithm: {name}")),
                ));
            }
            let KeyAlgorithm::Hmac { hash, .. } = rec.algorithm else {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::InvalidAccessError("HMAC verify requires an HMAC key".into()),
                ));
            };
            let sig = extract_buffer_source(vm, &sig_v).map_err(|e| throw_crypto_err(vm, e))?;
            let data = extract_buffer_source(vm, &data_v).map_err(|e| throw_crypto_err(vm, e))?;
            Ok(Value::Bool(hmac_verify(hash, &rec.raw_bytes, &data, &sig)))
        });
        global_set(vm, "__nirvanaSubtleVerify", Value::Object(f));
    }

    // 10. __nirvanaSubtleDeriveBits(algorithm, baseKey, length) -> ArrayBuffer
    {
        let st = store.clone();
        let f = host_fn(vm, "__nirvanaSubtleDeriveBits", 3, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let len_f = arg_num(vm, args, 2, -1.0);
            if !len_f.is_finite() || len_f < 0.0 {
                return Err(throw_crypto_err(
                    vm,
                    CryptoError::OperationError("deriveBits length must be a non-negative integer".into()),
                ));
            }
            let bytes = compute_derive_bits(vm, &st, &algo_v, &key_v, len_f as usize, "deriveBits")
                .map_err(|e| throw_crypto_err(vm, e))?;
            Ok(new_array_buffer(vm, bytes))
        });
        global_set(vm, "__nirvanaSubtleDeriveBits", Value::Object(f));
    }

    // 11. __nirvanaSubtleDeriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages) -> CryptoKey
    {
        let st = store;
        let f = host_fn(vm, "__nirvanaSubtleDeriveKey", 5, move |vm, _this, args, _| -> R {
            let algo_v = arg(args, 0);
            let key_v = arg(args, 1);
            let derived_type_v = arg(args, 2);
            let extractable = arg(args, 3).truthy();
            let usages_v = arg(args, 4);
            let usages = extract_usages(vm, &usages_v).map_err(|e| throw_crypto_err(vm, e))?;

            let (derived_algo, length_bits) = parse_derived_key_spec(vm, &derived_type_v)
                .map_err(|e| throw_crypto_err(vm, e))?;
            let raw = compute_derive_bits(vm, &st, &algo_v, &key_v, length_bits, "deriveKey")
                .map_err(|e| throw_crypto_err(vm, e))?;
            let rec = st.borrow_mut().insert(extractable, derived_algo, usages, raw);
            Ok(make_crypto_key_object(vm, &rec))
        });
        global_set(vm, "__nirvanaSubtleDeriveKey", Value::Object(f));
    }

    if let Err(e) = eval_cached_prelude!(vm, SUBTLE_CRYPTO_PRELUDE, "nirvana:subtle_crypto") {
        eprintln!("nirvana_js: subtle_crypto prelude failed: {e}");
    }
}

impl CryptoError {
    #[allow(non_snake_case)]
    fn SyntaxError_or_DataError_extractable() -> Self {
        Self::DataError("PBKDF2 and HKDF keys must not be extractable".into())
    }
}

const SUBTLE_CRYPTO_PRELUDE: &str = r#"
(function() {
    var g = globalThis;
    if (typeof g.crypto !== 'object' || g.crypto === null) {
        g.crypto = {};
    }

    var nativeUUID = g.__nirvanaCryptoRandomUUID;
    if (typeof nativeUUID === 'function') {
        g.crypto.randomUUID = function randomUUID() {
            return nativeUUID();
        };
    }

    function CryptoKey() {}
    if (typeof g.CryptoKey === 'undefined') {
        g.CryptoKey = CryptoKey;
    }

    function wrapKey(obj) {
        if (obj && typeof obj === 'object') {
            try { Object.setPrototypeOf(obj, g.CryptoKey.prototype); } catch (e) {}
        }
        return obj;
    }

    function toCryptoRejection(err) {
        if (err && typeof err.message === 'string') {
            var idx = err.message.indexOf(': ');
            if (idx > 0) {
                var name = err.message.slice(0, idx);
                var msg = err.message.slice(idx + 2);
                if (typeof g.DOMException === 'function' && name !== 'TypeError') {
                    return Promise.reject(new g.DOMException(msg, name));
                }
            }
        }
        return Promise.reject(err);
    }

    function SubtleCrypto() {}
    if (typeof g.SubtleCrypto === 'undefined') {
        g.SubtleCrypto = SubtleCrypto;
    }

    var _digest = g.__nirvanaSubtleDigest;
    var _importKey = g.__nirvanaSubtleImportKey;
    var _exportKey = g.__nirvanaSubtleExportKey;
    var _generateKey = g.__nirvanaSubtleGenerateKey;
    var _encrypt = g.__nirvanaSubtleEncrypt;
    var _decrypt = g.__nirvanaSubtleDecrypt;
    var _sign = g.__nirvanaSubtleSign;
    var _verify = g.__nirvanaSubtleVerify;
    var _deriveBits = g.__nirvanaSubtleDeriveBits;
    var _deriveKey = g.__nirvanaSubtleDeriveKey;

    var subtle = Object.create(g.SubtleCrypto.prototype);

    subtle.digest = function digest(algorithm, data) {
        try {
            return Promise.resolve(_digest(algorithm, data));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.importKey = function importKey(format, keyData, algorithm, extractable, keyUsages) {
        try {
            return Promise.resolve(wrapKey(_importKey(format, keyData, algorithm, !!extractable, keyUsages)));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.exportKey = function exportKey(format, key) {
        try {
            return Promise.resolve(_exportKey(format, key));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.generateKey = function generateKey(algorithm, extractable, keyUsages) {
        try {
            return Promise.resolve(wrapKey(_generateKey(algorithm, !!extractable, keyUsages)));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.encrypt = function encrypt(algorithm, key, data) {
        try {
            return Promise.resolve(_encrypt(algorithm, key, data));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.decrypt = function decrypt(algorithm, key, data) {
        try {
            return Promise.resolve(_decrypt(algorithm, key, data));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.sign = function sign(algorithm, key, data) {
        try {
            return Promise.resolve(_sign(algorithm, key, data));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.verify = function verify(algorithm, key, signature, data) {
        try {
            return Promise.resolve(_verify(algorithm, key, signature, data));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.deriveBits = function deriveBits(algorithm, baseKey, length) {
        try {
            return Promise.resolve(_deriveBits(algorithm, baseKey, length));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    subtle.deriveKey = function deriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages) {
        try {
            return Promise.resolve(wrapKey(_deriveKey(algorithm, baseKey, derivedKeyType, !!extractable, keyUsages)));
        } catch (e) {
            return toCryptoRejection(e);
        }
    };

    g.crypto.subtle = subtle;
})();
"#;
